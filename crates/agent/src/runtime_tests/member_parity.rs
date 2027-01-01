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
use querymt_agent_delegation::RosterHandle as _;
use querymt_agent_kernel::extension::PortId;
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
    fixture_configured(features, crate::worktree::DelegationIsolation::Inherit).await
}

/// [`fixture_with`], with the isolation the delegate `coder` is configured
/// with.
async fn fixture_configured(
    features: impl FnOnce(crate::api::AgentBuilder) -> crate::api::AgentBuilder,
    isolation: crate::worktree::DelegationIsolation,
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
                .isolation(isolation)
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
    parent: &crate::agent::AgentRuntime,
    member: &crate::agent::AgentRuntime,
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
        use querymt_agent_kernel::extension::hook_stages::*;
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
    let facts = |handle: &crate::agent::AgentRuntime| {
        [
            (
                "skills",
                handle
                    .runtime_state()
                    .get::<querymt_agent_skills::extension::SkillsState>()
                    .is_some_and(|state| state.catalog.is_some()),
            ),
            ("middleware", !handle.config.middleware_drivers.is_empty()),
            (
                "worktree",
                querymt_agent_worktree::WorktreeExtension::service_of(handle).is_some(),
            ),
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
/// root: it has no scheduler, no delegation of its own and, unless its
/// specification declares `hooks`, no hooks.
fn accepted_differences() -> Vec<(String, &'static str)> {
    const NO_HOOKS: &str = "the member declares no hooks";
    let mut accepted: Vec<(String, &'static str)> = [
        "session_end",
        "session_start",
        // `user_prompt_submit` and `post_tool_use` are not listed: repository
        // knowledge delivery handles them in every runtime, a member's
        // included (task 7.3), so they are no longer a difference.
        "pre_tool_use",
        "permission_request",
        "context",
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
        format!("port:{}", PortId::MemberRuntimes),
        "a member has no members: the delegation extension, which provides the list, is the root's",
    ));
    accepted.push((
        format!("port:{}", PortId::ScheduleControl),
        "a member has no scheduler: only the root's extensions list one",
    ));
    for method in ["querymt/session/btw", "querymt/session/btwCancel"] {
        accepted.push((
            format!("method:{method}"),
            "the root ACP adapter owns the submitting client's private bridge and calls the owning session actor; a derived member has no ACP adapter",
        ));
    }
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
    // `ProfileHost` (task 7.9, design D2): the profiles extension installs on
    // a member as it does on its parent, so the port is provided on both. A
    // member has no profile manager of its own: its host is not configured
    // and answers as a runtime without profiles (the root's host places and
    // binds the member's sessions).
    let member_profiles = member
        .ports()
        .profile_host()
        .expect("a member provides the ProfileHost port");
    assert!(!member_profiles.configured());
    assert!(member_profiles.list_profiles().await.unwrap().is_empty());
    assert!(member_profiles.active_profile_id().await.is_empty());
    assert!(member_profiles.materialized_runtimes().await.is_empty());
    assert!(parent.ports().profile_host().is_some());
    fixture.agent.shutdown().await;
}

/// A member whose specification has `hooks` handles the hook stages like its
/// root does: the hooks installer gives it the hooks extension. The member
/// without hooks of `member_gets_what_its_parent_provides` is the contrast.
#[tokio::test]
async fn member_with_hooks_handles_the_hook_stages() {
    use super::hook_stages::{DelegateRig, delegate_rig, group};
    let rig = delegate_rig(
        |_| {
            let hooks = |command: &str| HooksConfig {
                enabled: true,
                user_prompt_submit: group(command.to_string()),
                ..HooksConfig::default()
            };
            (
                hooks("true"),
                vec![DelegateRig::new("coder", false, hooks("true"))],
            )
        },
        |_| Arc::new(|_, _| Ok(MockChatResponse::text_only("done"))),
    )
    .await;
    let parent = rig.agent.inner();
    let member = rig.agent.delegate("coder").expect("the delegate is built");

    let stages: Vec<_> = differences(&parent, &member)
        .into_iter()
        .filter(|difference| difference.starts_with("stage:"))
        .collect();
    assert!(
        stages.is_empty(),
        "a member with hooks handles every hook stage its root handles: {stages:?}"
    );
    rig.agent.shutdown().await;
}

/// The runtime `AgentBuilder::build` returns and the member derived from it
/// each have the auth, models and recipes extensions (task 8.7, deviations.md
/// DEV-131 point 7): the composition root lists them, whichever package
/// provides them.
#[tokio::test]
async fn built_root_and_its_member_have_the_auth_models_and_recipes_extensions() {
    let fixture = fixture().await;
    let parent = fixture.agent.inner();
    let member = fixture
        .agent
        .delegate("coder")
        .expect("the delegate is built");
    for (name, runtime) in [("root", &parent), ("member", &member)] {
        let installed: Vec<String> = runtime
            .extension_start_order()
            .iter()
            .map(ToString::to_string)
            .collect();
        for id in ["auth", "models", "recipes"] {
            assert_eq!(
                installed
                    .iter()
                    .filter(|installed| *installed == id)
                    .count(),
                1,
                "the {name} has the {id} extension exactly once: {installed:?}"
            );
        }
    }
    fixture.agent.shutdown().await;
}

/// The root `AgentBuilder::build` returns has the three defaults and the step
/// limit of its `max_steps` (first in the chain), and the member derived from
/// it has the three defaults through the parent's member installer. A member
/// has no `max_steps`, so no step limit (task 8.8, deviations.md DEV-128
/// point 6, DEV-159).
#[tokio::test]
async fn built_root_and_its_member_have_the_three_defaults_and_the_root_its_step_limit() {
    let fixture = fixture_with(|builder| builder.max_steps(7)).await;
    let parent = fixture.agent.inner();
    let member = fixture
        .agent
        .delegate("coder")
        .expect("the delegate is built");
    let defaults = [
        "ContextMiddleware",
        "OutputLimitRecoveryMiddleware",
        "ParallelEditGuard",
    ];
    let names = |runtime: &crate::agent::AgentRuntime| -> Vec<&'static str> {
        runtime
            .config
            .middleware_drivers
            .iter()
            .map(|driver| driver.name())
            .collect()
    };
    let max_steps = |runtime: &crate::agent::AgentRuntime| {
        runtime
            .config
            .create_driver()
            .limits()
            .and_then(|limits| limits.max_steps)
    };
    assert_eq!(names(&parent), defaults, "root");
    assert_eq!(names(&member), defaults, "member");
    assert_eq!(max_steps(&parent), Some(7), "the root's step limit");
    assert_eq!(
        parent.config.create_driver().len(),
        4,
        "limit, then defaults"
    );
    assert_eq!(max_steps(&member), None, "a member has no max_steps");
    fixture.agent.shutdown().await;
}

/// The root `AgentBuilder::build` returns and the member derived from it each
/// have a handler for `/worktree` (the worktree extension, from the
/// composition root and from the parent's member installer), and each
/// refuses restricted cold resume when a workspace service is set. The root
/// has no hooks and no MCP servers, so the refusal is the worktree
/// extension's predicate (deviations.md DEV-123 point 4).
#[tokio::test]
async fn built_root_and_its_member_handle_worktree_and_refuse_restricted_cold_resume() {
    use querymt_agent_core::slash::builtin::Builtin;

    let dir = tempfile::tempdir().unwrap();
    let workspaces = tempfile::tempdir().unwrap();
    let mut mock = MockLlmProvider::new();
    mock.expect_chat()
        .times(0..)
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
    let agent = Agent::builder()
        .provider("mock", "mock-model")
        .cwd(dir.path())
        .tools(["delegate"])
        .delegate("coder", |member| member.provider("mock", "mock-model"))
        .workspace(crate::config::WorkspaceSettings {
            storage_root: Some(workspaces.path().to_path_buf()),
            ..crate::config::WorkspaceSettings::enabled()
        })
        .infra(AgentInfra {
            plugin_registry: Arc::new(registry),
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .build()
        .await
        .unwrap();
    let root = agent.inner();
    let member = agent.delegate("coder").expect("the delegate is built");
    for (name, runtime) in [("root", &root), ("member", &member)] {
        assert!(
            querymt_agent_worktree::WorktreeExtension::service_of(runtime).is_some(),
            "{name} has a workspace service"
        );
        assert!(!runtime.config.has_owner_rules(), "{name} has no hooks");
        assert!(
            runtime.ports().builtin_command(Builtin::Worktree).is_some(),
            "{name} has a /worktree handler"
        );
        assert!(
            !runtime
                .session_materializer
                .supports_restricted_cold_resume(),
            "{name} refuses restricted cold resume"
        );
    }
    agent.shutdown().await;
}

/// The kernel asks "a `SessionPlacement` provider is installed" where it used
/// to ask "the configuration has a workspace service" (task 8.11 part 3,
/// design D6): for the root and for its member, with a service the provider is
/// present and `supports_local_workspaces` is true; with the extension
/// installed and no service the provider is absent and it is false.
#[tokio::test]
async fn the_placement_provider_follows_the_service_for_a_root_and_its_member() {
    for with_service in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let workspaces = tempfile::tempdir().unwrap();
        let mut mock = MockLlmProvider::new();
        mock.expect_chat()
            .times(0..)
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
        let mut builder = Agent::builder()
            .provider("mock", "mock-model")
            .cwd(dir.path())
            .tools(["delegate"])
            .delegate("coder", |member| member.provider("mock", "mock-model"));
        if with_service {
            builder = builder.workspace(crate::config::WorkspaceSettings {
                storage_root: Some(workspaces.path().to_path_buf()),
                ..crate::config::WorkspaceSettings::enabled()
            });
        }
        let agent = builder
            .infra(AgentInfra {
                plugin_registry: Arc::new(registry),
                storage: Some(storage),
                session_mcp_attachment_source: None,
                event_fanout: None,
            })
            .build()
            .await
            .unwrap();
        let root = agent.inner();
        let member = agent.delegate("coder").expect("the delegate is built");
        for (name, runtime) in [("root", &root), ("member", &member)] {
            assert_eq!(
                runtime.ports().session_placement().is_some(),
                with_service,
                "{name}: the provider follows the service"
            );
            assert_eq!(
                runtime.supports_local_workspaces(),
                with_service,
                "{name}: supports_local_workspaces follows the provider"
            );
            assert_eq!(
                querymt_agent_worktree::WorktreeExtension::service_of(runtime).is_some(),
                with_service,
                "{name}: the extension holds the service"
            );
        }
        agent.shutdown().await;
    }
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
    handle: Arc<crate::agent::AgentRuntime>,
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
                        content: Some(serde_json::json!({"q0": "Allow for this session"})),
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
    handle: Arc<crate::agent::AgentRuntime>,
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

/// A delegate session held for a running delegation is not unloaded (deviations.md
/// DEV-91 point 8), for a member built by `build_local_member` in a root from
/// `Agent::builder()`: the hold is taken by a running isolated delegation of
/// that root, and the root's unload checks see it; the delegation releases it
/// when it ends. The checks run while the delegate's turn is over and its
/// session idle but the delegation still verifies in the delegate's checkout
/// (a verification step that waits for the test), so only the hold keeps the
/// session busy.
#[tokio::test]
async fn a_delegate_session_held_for_a_running_delegation_is_not_unloaded() {
    use crate::session::domain::{Delegation, DelegationStatus};

    let workspaces = tempfile::tempdir().unwrap();
    let signals = tempfile::tempdir().unwrap();
    let verifying = signals.path().join("verifying");
    let finish = signals.path().join("finish");
    let fixture = fixture_configured(
        |builder| {
            builder
                .workspace(crate::config::WorkspaceSettings {
                    storage_root: Some(workspaces.path().to_path_buf()),
                    ..crate::config::WorkspaceSettings::enabled()
                })
                .delegation_settings(crate::config::DelegationSettings {
                    verification: true,
                    ..Default::default()
                })
        },
        crate::worktree::DelegationIsolation::Isolated,
    )
    .await;
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(args)
            .current_dir(fixture.dir.path())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "initial"]);
    let root = fixture.agent.inner();
    let member = fixture
        .agent
        .delegate("coder")
        .expect("the delegate is built");
    // The delegate asks for its skill, the test answers, the delegate's turn
    // ends and the delegation verifies in the private checkout it holds until
    // the test lets the verification finish.
    let mut events = member.subscribe_events();

    let parent = root
        .new_session(NewSessionRequest::new(fixture.dir.path().to_path_buf()))
        .await
        .unwrap()
        .session_id
        .to_string();
    let store = fixture.agent.storage_backend().session_store();
    let parent_row = store.get_session(&parent).await.unwrap().expect("row");
    let delegation = store
        .create_delegation(Delegation {
            id: 0,
            public_id: String::new(),
            session_id: parent_row.id,
            task_id: None,
            target_agent_id: "coder".into(),
            objective: "a task the delegate waits on".into(),
            objective_hash: Default::default(),
            context: None,
            constraints: None,
            expected_output: None,
            verification_spec: Some(crate::verification::VerificationSpec {
                description: "waits for the test".into(),
                strategy: Default::default(),
                steps: vec![crate::verification::VerificationStep::ToolCall {
                    tool_name: "shell".into(),
                    arguments: serde_json::json!({
                        "command": format!(
                            "touch '{}'; while [ ! -f '{}' ]; do sleep 0.05; done",
                            verifying.display(),
                            finish.display()
                        ),
                        "timeout_secs": 60,
                    }),
                    expectation: crate::verification::Expectation::Success,
                    error_message: None,
                }],
            }),
            planning_summary: None,
            status: DelegationStatus::Requested,
            retry_count: 0,
            created_at: time::OffsetDateTime::now_utc(),
            completed_at: None,
            isolation: crate::worktree::DelegationIsolation::Isolated,
        })
        .await
        .unwrap();
    let delegation_id = delegation.public_id.clone();
    root.config
        .emit_event_persisted(
            &parent,
            AgentEventKind::DelegationRequested {
                delegation,
                tool_call_id: Some("call-1".into()),
                batch_id: None,
                cycle_id: None,
                handoff_from: None,
            },
        )
        .await
        .unwrap();
    let (elicitation_id, session_id) = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let envelope = events.recv().await.expect("the event stream is open");
            if let AgentEventKind::ElicitationRequested { elicitation_id, .. } = envelope.kind() {
                break (elicitation_id.clone(), envelope.session_id().to_string());
            }
        }
    })
    .await
    .expect("the delegate asks for its skill");
    assert_ne!(session_id, parent, "the question is the delegate session's");
    assert!(root.registry.lock().await.get(&session_id).is_none());
    assert!(member.registry.lock().await.get(&session_id).is_some());

    crate::elicitation::take_pending_elicitation_sender(&member, &elicitation_id)
        .await
        .expect("the approval is pending")
        .send(ElicitationResponse {
            action: ElicitationAction::Accept,
            content: Some(serde_json::json!({"q0": "Allow for this session"})),
        })
        .expect("the delegate is still waiting");
    // The delegate's turn is over (verification starts after it returns)
    // and the delegation, still running, verifies in the held checkout.
    tokio::time::timeout(Duration::from_secs(30), async {
        while !verifying.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the delegation verifies");

    assert!(
        root.session_is_busy(&session_id).await.unwrap(),
        "a held member session is busy when asked of the root"
    );
    assert!(
        root.unload_session_if_idle(&session_id).await.unwrap(),
        "a held member session is reported busy and left alone"
    );
    assert!(
        member.registry.lock().await.get(&session_id).is_some(),
        "the held session was not unloaded"
    );

    // The delegation ends: it releases its hold before it reports its end.
    std::fs::write(&finish, "").unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let status = store
                .get_delegation(&delegation_id)
                .await
                .unwrap()
                .expect("row")
                .status;
            if status != DelegationStatus::Running && status != DelegationStatus::Requested {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the delegation ends");
    assert!(!root.session_is_busy(&session_id).await.unwrap());
    assert!(!root.unload_session_if_idle(&session_id).await.unwrap());
    assert!(
        member.registry.lock().await.get(&session_id).is_none(),
        "the idle member session was unloaded in its member"
    );
    fixture.agent.shutdown().await;
}

/// A pending elicitation of a member built by `build_local_member` is found
/// from the root of `Agent::builder()` (deviations.md DEV-91 point 8): the
/// kernel's walk reaches the member through the member-runtimes port that
/// the delegation extension provides.
#[tokio::test]
async fn pending_elicitations_of_a_member_are_found_from_the_root() {
    use crate::elicitation::{
        InteractionKind, PendingElicitation, PendingElicitationForm,
        take_pending_elicitation_sender,
    };
    let fixture = fixture().await;
    let root = fixture.agent.inner();
    let member = fixture
        .agent
        .delegate("coder")
        .expect("the delegate is built");

    let (sender, answer) = tokio::sync::oneshot::channel();
    member.pending_elicitations().lock().await.insert(
        "member-elicitation".to_string(),
        PendingElicitation {
            session_id: "member-session".to_string(),
            form: PendingElicitationForm::default(),
            kind: InteractionKind::Elicitation,
            owner_authority: None,
            run_id: None,
            tool_call_id: None,
            delivery_generation: 0,
            delivery_connection: None,
            sender,
        },
    );
    assert!(
        take_pending_elicitation_sender(&root, "unknown")
            .await
            .is_none()
    );
    let sender = take_pending_elicitation_sender(&root, "member-elicitation")
        .await
        .expect("the member's pending elicitation is found from the root");
    sender
        .send(ElicitationResponse {
            action: ElicitationAction::Accept,
            content: None,
        })
        .unwrap();
    assert_eq!(answer.await.unwrap().action, ElicitationAction::Accept);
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
