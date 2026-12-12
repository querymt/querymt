//! A member runtime has what its parent provides (design D3, task 7.8).
//!
//! `member_gets_what_its_parent_provides` builds the production composition
//! (`Agent::builder()` with hooks, skills and a delegate), takes the member
//! delegation built (`build_local_member` -> `derive_member`) and compares it
//! with its parent for every `PortId`, every stage and every session-scoped
//! method. Each difference must be on the list of accepted differences with
//! its reason, and each entry of that list must still be a difference.
//!
//! The skill tests assert, for a root built by `Agent::builder()` and for a
//! member built by `build_local_member`, that the skill tool is offered and
//! that a grant given in one turn is still there in the next.

use crate::acp::protocol::{ContentBlock, NewSessionRequest, PromptRequest, TextContent};
use crate::api::{Agent, AgentInfra};
use crate::config::{
    HookCommandConfig, HookHandlerConfig, HooksConfig, MatcherGroupConfig, PermissionLevel,
    SkillPermissions, SkillsConfig,
};
use crate::elicitation::{ElicitationAction, ElicitationResponse};
use crate::events::AgentEventKind;
use crate::send_agent::SendAgent as _;
use crate::test_utils::{
    MockChatResponse, MockLlmProvider, SharedLlmProvider, TestProviderFactory,
    mock_plugin_registry_in, mock_querymt_tool_call,
};
use querymt_agent_runtime::extension::PortId;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the scripted model was sent with one request.
#[derive(Clone, Default)]
struct Seen {
    tools: Vec<String>,
    text: String,
}

struct Fixture {
    agent: Agent,
    seen: Arc<Mutex<Vec<Seen>>>,
    dir: tempfile::TempDir,
    _plugins: tempfile::TempDir,
}

fn write_skill(dir: &Path) {
    let skill = dir.join("review");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: review\nid: review\ndescription: Reviews code\n---\nREVIEW-BODY\n",
    )
    .unwrap();
}

fn skills_asking(dir: &Path) -> SkillsConfig {
    let mut permissions = SkillPermissions::default();
    permissions
        .patterns
        .insert("*".into(), PermissionLevel::Ask);
    SkillsConfig {
        enabled: true,
        include_external: false,
        paths: vec![dir.to_path_buf()],
        permissions,
        ..Default::default()
    }
}

/// A root with hooks, skills and the delegate `coder`, which has its own
/// skills; the model loads the skill `review` in every other request.
async fn fixture() -> Fixture {
    fixture_with(|builder| builder).await
}

/// The same root, with what `features` adds to its builder.
async fn fixture_with(
    features: impl FnOnce(crate::api::AgentBuilder) -> crate::api::AgentBuilder,
) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    write_skill(dir.path());
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let mut mock = MockLlmProvider::new();
    let record = seen.clone();
    mock.expect_chat_with_tools()
        .returning(move |messages, tools| {
            let text = messages
                .iter()
                .flat_map(|message| message.portable_input_parts())
                .map(|part| match part {
                    querymt::chat::ChatInputPart::Text { text } => text,
                    other => format!("{other:?}"),
                })
                .collect::<Vec<_>>()
                .join("\n");
            let mut seen = record.lock().unwrap();
            seen.push(Seen {
                tools: tools
                    .unwrap_or_default()
                    .iter()
                    .map(|tool| tool.function.name.clone())
                    .collect(),
                text,
            });
            // Request 0, 2, ...: the model loads the skill; 1, 3, ...: it is done.
            Ok(if (seen.len() - 1).is_multiple_of(2) {
                MockChatResponse::with_tools(
                    "loading",
                    vec![mock_querymt_tool_call(
                        "call-skill",
                        "skill",
                        r#"{"name":"review"}"#,
                    )],
                )
            } else {
                MockChatResponse::text_only("done")
            }
            .into())
        });
    mock.expect_chat()
        .returning(|_| Ok(MockChatResponse::text_only("done").into()));
    mock.expect_tools().return_const(None).times(0..);
    let plugins = tempfile::tempdir().unwrap();
    let registry = mock_plugin_registry_in(
        plugins.path(),
        Arc::new(TestProviderFactory::new(SharedLlmProvider::new(
            mock,
            vec![],
        ))),
    )
    .unwrap();
    let storage = Arc::new(
        crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
            .await
            .unwrap(),
    );
    let hooks = HooksConfig {
        enabled: true,
        user_prompt_submit: vec![MatcherGroupConfig {
            matcher: None,
            hooks: vec![HookHandlerConfig::Command(HookCommandConfig {
                command: "true".into(),
                timeout_sec: Some(10),
                ..HookCommandConfig::default()
            })],
        }],
        ..HooksConfig::default()
    };
    let skills = skills_asking(dir.path());
    let member_skills = skills.clone();
    let builder = Agent::builder()
        .provider("mock", "mock-model")
        .cwd(dir.path())
        .tools(["skill", "delegate"])
        .skills(skills)
        .hooks(hooks)
        .delegate("coder", move |member| {
            member
                .provider("mock", "mock-model")
                .tools(["skill"])
                .skills(member_skills)
        });
    let agent = features(builder)
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await
        .unwrap();
    Fixture {
        agent,
        seen,
        dir,
        _plugins: plugins,
    }
}

/// Differences between two runtimes, as `kind:name`.
fn differences(
    parent: &crate::agent::LocalAgentHandle,
    member: &crate::agent::LocalAgentHandle,
) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for port in PortId::ALL {
        if parent.ports().provides(port) != member.ports().provides(port) {
            found.insert(format!("port:{port}"));
        }
    }
    macro_rules! stages {
        ($($stage:ty),* $(,)?) => {$(
            if parent.handles_stage::<$stage>() != member.handles_stage::<$stage>() {
                found.insert(format!("stage:{}", <$stage as querymt_agent_core::stage::Stage>::NAME));
            }
        )*};
    }
    {
        use querymt_agent_runtime::extension::hook_stages::*;
        use querymt_agent_services::control::delegation_stages::*;
        stages!(
            SessionEndRequest,
            SessionStartRequest,
            UserPromptSubmitRequest,
            PreToolUseRequest,
            PermissionRequestRequest,
            ContextHookRequest,
            PostToolUseRequest,
            StopRequest,
            PreCompactionRequest,
            PostCompactionRequest,
            PreDelegationRequest,
            DelegationStartRequest,
            PostDelegationRequest,
            DelegationFailureRequest,
            SubagentChangeRequest,
        );
    }
    // What the installers of the features write to a member's configuration
    // (until those fields move into the extensions, tasks 7.3, 7.4, 8.3).
    let facts = |handle: &crate::agent::LocalAgentHandle| {
        [
            ("skills", handle.config.skill_catalog.is_some()),
            ("middleware", !handle.config.middleware_drivers.is_empty()),
            ("worktree", handle.config.workspace_service().is_some()),
            (
                "repository knowledge",
                handle.config.repository_knowledge.is_some(),
            ),
        ]
    };
    for ((name, in_parent), (_, in_member)) in facts(parent).into_iter().zip(facts(member)) {
        if in_parent != in_member {
            found.insert(format!("config:{name}"));
        }
    }
    let parent_methods: BTreeSet<_> = parent.session_scoped_methods().into_iter().collect();
    let member_methods: BTreeSet<_> = member.session_scoped_methods().into_iter().collect();
    for method in parent_methods.symmetric_difference(&member_methods) {
        found.insert(format!("method:{method}"));
    }
    found
}

/// What a member does not get from its parent, and why. A member is not a
/// root: it has no scheduler, no delegation of its own and no hooks.
fn accepted_differences() -> Vec<(String, &'static str)> {
    const NO_HOOKS: &str = "a member has no hooks of its own: `MemberBuildSpec::hooks` is read by no production code, so the hooks extension has no installer (design Open Questions, \"Do members run hooks?\")";
    let mut accepted: Vec<(String, &'static str)> = [
        "session_end",
        "session_start",
        "user_prompt_submit",
        "pre_tool_use",
        "permission_request",
        "context",
        "post_tool_use",
        "stop",
        "pre_compaction",
        "post_compaction",
    ]
    .into_iter()
    .map(|name| (format!("stage:{name}"), NO_HOOKS))
    .collect();
    accepted.extend(
        [
            "pre_delegation",
            "delegation_start",
            "post_delegation",
            "delegation_failure",
            "subagent_change",
        ]
        .into_iter()
        .map(|name| (format!("stage:{name}"), NO_HOOKS)),
    );
    accepted.push((
        format!("port:{}", PortId::MemberInstaller),
        "a member derives no members: it has no roster",
    ));
    accepted.push((
        format!("port:{}", PortId::ScheduleControl),
        "a member has no scheduler: only the root's extensions list one",
    ));
    accepted
}

/// Covers agent-extensions / Delegate with its own skills, hooks and
/// middleware, / Second profile (the member is derived the way a profile's
/// roster derives its members).
#[tokio::test]
async fn member_gets_what_its_parent_provides() {
    // With a workspace service and repository knowledge, so that the
    // worktree and the knowledge-delivery installers have something to give.
    let workspaces = tempfile::tempdir().unwrap();
    let fixture = fixture_with(|builder| {
        builder
            .workspace(crate::config::WorkspaceSettings {
                storage_root: Some(workspaces.path().to_path_buf()),
                ..crate::config::WorkspaceSettings::enabled()
            })
            .repository_knowledge(crate::config::RepositoryKnowledgeSettings::enabled())
    })
    .await;
    let parent = fixture.agent.inner();
    let member = fixture
        .agent
        .delegate("coder")
        .expect("the delegate is built");

    let found = differences(&parent, &member);
    let accepted = accepted_differences();
    let accepted_names: BTreeSet<String> = accepted.iter().map(|(name, _)| name.clone()).collect();

    let unexplained: Vec<_> = found.difference(&accepted_names).collect();
    assert!(
        unexplained.is_empty(),
        "the member lacks what its parent provides, with no accepted reason: {unexplained:?}"
    );
    let stale: Vec<_> = accepted_names.difference(&found).collect();
    assert!(
        stale.is_empty(),
        "accepted differences that are no longer differences: {stale:?}"
    );
    fixture.agent.shutdown().await;
}

/// Covers agent-extensions / Delegate with its own skills, hooks and
/// middleware (the middleware part): the middleware entries of a member's
/// specification are installed on it, and only on it.
#[tokio::test]
async fn delegate_gets_the_middleware_of_its_own_specification() {
    use crate::config::{MemberBuildSpec, MiddlewareEntry};
    use crate::delegation::roster::AgentId;

    let fixture = fixture().await;
    let root = fixture.agent.inner();
    let spec = |id: &str, middleware: Vec<MiddlewareEntry>| {
        let mut spec = MemberBuildSpec::new(AgentId::try_from(id).unwrap());
        spec.llm_config = Some(
            querymt::LLMParams::new()
                .provider("mock")
                .model("mock-model"),
        );
        spec.middleware = middleware;
        spec
    };
    root.add_roster_spec(spec(
        "limited",
        vec![MiddlewareEntry {
            middleware_type: "limits".into(),
            config: serde_json::json!({"max_steps": 7}),
        }],
    ))
    .await
    .unwrap();
    root.add_roster_spec(spec("plain", vec![])).await.unwrap();

    let drivers = |id: &str| -> Vec<&'static str> {
        fixture
            .agent
            .delegate(id)
            .expect("the member is built")
            .config
            .middleware_drivers
            .iter()
            .map(|driver| driver.name())
            .collect()
    };
    assert!(drivers("limited").contains(&"LimitsMiddleware"));
    assert!(!drivers("plain").contains(&"LimitsMiddleware"));
    fixture.agent.shutdown().await;
}

/// Answers the skill approval of `handle` with "Allow for this session"
/// when it is asked.
fn answer_skill_approval(
    handle: Arc<crate::agent::LocalAgentHandle>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) -> tokio::task::JoinHandle<usize> {
    let mut events = handle.subscribe_events();
    tokio::spawn(async move {
        let mut asked = 0;
        while let Some(Ok(envelope)) = tokio::select! {
            _ = &mut stop => None,
            received = events.recv() => Some(received),
        } {
            if let AgentEventKind::ElicitationRequested { elicitation_id, .. } = envelope.kind() {
                asked += 1;
                let sender =
                    crate::elicitation::take_pending_elicitation_sender(&handle, elicitation_id)
                        .await
                        .expect("the approval is pending");
                sender
                    .send(ElicitationResponse {
                        action: ElicitationAction::Accept,
                        content: Some(serde_json::json!({"selection": "Allow for this session"})),
                    })
                    .expect("the turn is still waiting");
            }
        }
        asked
    })
}

/// Two turns of one session: the model loads the skill in each. The first
/// turn asks and is answered "Allow for this session"; the second must not
/// ask again.
async fn skill_is_offered_and_its_grant_outlives_the_turn(
    fixture: &Fixture,
    handle: Arc<crate::agent::LocalAgentHandle>,
) {
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let answers = answer_skill_approval(handle.clone(), stopped);
    let session = handle
        .new_session(NewSessionRequest::new(fixture.dir.path().to_path_buf()))
        .await
        .unwrap()
        .session_id
        .to_string();
    let prompt = |text: &str| {
        PromptRequest::new(
            session.clone(),
            vec![ContentBlock::Text(TextContent::new(text))],
        )
    };

    tokio::time::timeout(Duration::from_secs(30), handle.prompt(prompt("first")))
        .await
        .expect("the first turn ends")
        .expect("the first turn succeeds");
    tokio::time::timeout(Duration::from_secs(30), handle.prompt(prompt("second")))
        .await
        .expect("the second turn ends: no approval is waited for")
        .expect("the second turn succeeds");

    let seen = fixture.seen.lock().unwrap().clone();
    assert!(
        seen.first()
            .is_some_and(|request| request.tools.iter().any(|tool| tool == "skill")),
        "the skill tool is offered: {:?}",
        seen.first().map(|request| request.tools.clone())
    );
    assert!(
        seen.iter()
            .filter(|request| request.text.contains("REVIEW-BODY"))
            .count()
            >= 2,
        "the skill was loaded in both turns"
    );
    stop.send(()).unwrap();
    assert_eq!(
        answers.await.unwrap(),
        1,
        "the grant of the first turn is there in the second: the user was asked once"
    );
    handle.shutdown().await;
}

/// A root built by `Agent::builder()` with a skill: the skill tool is
/// offered and a grant given in one turn persists to the next.
#[tokio::test]
async fn root_from_the_builder_offers_the_skill_tool_and_keeps_a_grant() {
    let fixture = fixture().await;
    let root = fixture.agent.inner().clone();
    skill_is_offered_and_its_grant_outlives_the_turn(&fixture, root).await;
}

/// A member built by `build_local_member` with a skill: the skill tool is
/// offered and a grant given in one turn persists to the next.
#[tokio::test]
async fn member_from_build_local_member_offers_the_skill_tool_and_keeps_a_grant() {
    let fixture = fixture().await;
    let member = fixture
        .agent
        .delegate("coder")
        .expect("the delegate is built");
    skill_is_offered_and_its_grant_outlives_the_turn(&fixture, member).await;
}
