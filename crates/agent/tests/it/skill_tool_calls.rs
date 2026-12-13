//! Skill tool calls through a turn: the grants of one session. Moved from the kernel's
//! `agent/execution/tool_calls.rs` with the skills extension (task 7.4a): the
//! tests need the real skills code and a turn, and reach the runtime through
//! its public handle and `test-support` fixtures; the catalog is installed
//! by the skills extension's factory.

use opentelemetry::Value;
use querymt_agent_core::events::{AgentEventKind, EventEnvelope};
use querymt_agent_runtime::agent::LocalAgentHandle;
use querymt_agent_runtime::agent::agent_config::AgentConfig;
use querymt_agent_runtime::agent::agent_config_builder::AgentConfigBuilder;
use querymt_agent_runtime::agent::core::McpToolState;
use querymt_agent_runtime::agent::execution::tool_calls::execute_tool_call;
use querymt_agent_runtime::agent::execution::turn::{Turn, TurnEnv};
use querymt_agent_runtime::extension::hook_stages::{
    PreToolPermissionDecision, PreToolUseRequest, PreToolUseResult,
};
use querymt_agent_runtime::extension::scripted_stage_tests::{Scripted, Stages};
use querymt_agent_runtime::session::backend::StorageBackend;
use querymt_agent_runtime::skills::extension::{SkillsSetup, factory as skills_factory};
use querymt_agent_runtime::test_utils::mcp_harness::{HarnessOptions, McpHarness, ScriptedSkill};
use querymt_agent_runtime::test_utils::{
    MockLlmProvider, SharedLlmProvider, TestAgent, mock_tool_call,
};
use querymt_agent_services::tools::trace_support::genai_trace::{assert_private, attr};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;

/// Everything published within `window`, in order.
async fn collect(
    rx: &mut broadcast::Receiver<Arc<EventEnvelope>>,
    window: Duration,
) -> Vec<EventEnvelope> {
    let deadline = tokio::time::Instant::now() + window;
    let mut out = Vec::new();
    while let Ok(received) = tokio::time::timeout_at(deadline, rx.recv()).await {
        match received {
            Ok(envelope) => out.push(Arc::unwrap_or_clone(envelope)),
            Err(broadcast::error::RecvError::Lagged(_)) => {}
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
    out
}

/// Run `skill harness.a` through `execute_tool_call`. When `answer` is
/// set, wait for the approval request and answer it with that label.
/// Returns the tool result and the approval requests the call raised.
async fn run_skill_call(
    config: &AgentConfig,
    handle: &querymt_agent_runtime::agent::LocalAgentHandle,
    exec: &TurnEnv,
    turn: &Turn,
    answer: Option<&str>,
) -> (querymt_agent_runtime::middleware::ToolResult, Vec<String>) {
    use querymt_agent_runtime::elicitation::{ElicitationAction, ElicitationResponse};

    let mut events = config.event_sink.fanout().subscribe();
    // Separate receiver so answering the request does not consume the
    // events counted below.
    let mut counted = config.event_sink.fanout().subscribe();
    let call = mock_tool_call("call-s", "skill", r#"{"name":"harness.a"}"#);
    let run = execute_tool_call(config, &call, exec, turn);
    let answer_task = async {
        let Some(label) = answer else {
            return;
        };
        let id = loop {
            let envelope = tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await
                .expect("approval event within 5s")
                .expect("fanout open");
            if let AgentEventKind::ElicitationRequested { elicitation_id, .. } = envelope.kind() {
                break elicitation_id.clone();
            }
        };
        querymt_agent_runtime::elicitation::take_pending_elicitation_sender(handle, &id)
            .await
            .expect("pending approval")
            .send(ElicitationResponse {
                action: ElicitationAction::Accept,
                content: Some(json!({"selection": label})),
            })
            .expect("tool still waiting");
    };
    let (result, ()) = tokio::join!(run, answer_task);
    let requested = collect(&mut counted, Duration::from_millis(100))
        .await
        .iter()
        .filter_map(|e| match e.kind() {
            AgentEventKind::ElicitationRequested { elicitation_id, .. } => {
                Some(elicitation_id.clone())
            }
            _ => None,
        })
        .collect();
    (result.unwrap(), requested)
}

/// Covers agent-skills / Session allow does not reach another session.
#[tokio::test]
async fn session_allow_does_not_reach_another_session() {
    use querymt_agent_runtime::skills::{SkillCatalog, SkillPermissions};

    let harness = McpHarness::start(HarnessOptions {
        skills: Some(vec![ScriptedSkill::new("a", "A")]),
        ..HarnessOptions::default()
    })
    .await;
    let agent =
        TestAgent::with_mock_provider(SharedLlmProvider::new(MockLlmProvider::new(), vec![])).await;
    let catalog = Arc::new(SkillCatalog::from_parts(
        querymt_agent_runtime::skills::SkillRegistry::new(),
        Arc::new(SkillPermissions::default()),
        vec![],
        false,
        std::path::PathBuf::from("."),
    ));
    let handle = LocalAgentHandle::from_config_with(
        Arc::new(agent.config.as_ref().clone()),
        vec![skills_factory(SkillsSetup::with_catalog(catalog))],
    );
    let config = handle.config.as_ref().clone();
    let (first, first_turn) = agent.turn_with_mcp(harness.tool_state.clone()).await;
    let (second, second_turn) = agent.turn_with_mcp(harness.tool_state.clone()).await;
    let first = first.tools_from(&config);
    let second = second.tools_from(&config);

    // The first session answers "Allow for this session".
    let (result, requested) = run_skill_call(
        &config,
        &handle,
        &first,
        &first_turn,
        Some("Allow for this session"),
    )
    .await;
    assert!(!result.is_error, "{:?}", result.content);
    assert_eq!(requested.len(), 1);

    // The same session loads the skill again without a prompt.
    let (result, requested) = run_skill_call(&config, &handle, &first, &first_turn, None).await;
    assert!(!result.is_error, "{:?}", result.content);
    assert!(requested.is_empty(), "granted session asked again");

    // Another session of the same agent is asked on its own.
    let (result, requested) =
        run_skill_call(&config, &handle, &second, &second_turn, Some("Allow")).await;
    assert!(!result.is_error, "{:?}", result.content);
    assert_eq!(requested.len(), 1, "other session must get its own prompt");
}

/// Moved from the kernel's `agent/execution/tool_calls.rs` `genai_trace_tests`
/// with the skills extension (task 7.4a, DEV-112): the real skill tool on
/// the turn's existing tool span, after the hooks.
#[tokio::test]
async fn genai_skill_identity_is_verified_after_hooks_on_the_existing_tool_span() {
    use querymt_agent_runtime::config::{PermissionLevel, SkillPermissions};
    use querymt_agent_runtime::skills::{
        SkillCatalog, registry::SkillRegistry, types::SkillSource,
    };
    use querymt_agent_runtime::tools::{Tool, ToolContext, ToolError, ToolRegistry};
    use querymt_agent_services::tools::trace_support::genai_trace::capture_info;

    struct UnrelatedSkill;
    #[async_trait::async_trait]
    impl Tool for UnrelatedSkill {
        fn name(&self) -> &str {
            "skill"
        }
        fn definition(&self) -> querymt::chat::Tool {
            querymt::chat::Tool {
                tool_type: "function".into(),
                function: querymt::chat::FunctionTool {
                    name: "skill".into(),
                    description: "".into(),
                    parameters: serde_json::json!({"type":"object"}),
                    strict: None,
                },
            }
        }
        async fn call(
            &self,
            _: serde_json::Value,
            _: &dyn ToolContext,
        ) -> Result<Vec<querymt::chat::ToolResultPart>, ToolError> {
            Ok(vec![querymt::chat::ToolResultPart::text("SECRET_RESPONSE")])
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("catalog");
    std::fs::create_dir(&skill_dir).unwrap();
    let path = skill_dir.join("SKILL.md");
    std::fs::write(&path, "---\nid: catalog.review\nname: Code Review\ndescription: SECRET_ARGUMENT\n---\nSECRET_RESPONSE\n").unwrap();
    let mut readonly = std::fs::metadata(&path).unwrap().permissions();
    readonly.set_readonly(true);
    std::fs::set_permissions(&path, readonly).unwrap();
    let fixture =
        TestAgent::with_mock_provider(SharedLlmProvider::new(MockLlmProvider::new(), vec![])).await;
    for mode in ["success", "rewrite", "unknown", "blocked", "custom"] {
        // The turn's tool set is cached per context, so each mode (own
        // config and catalog) needs its own context.
        let (exec, turn) = fixture.turn_with_mcp(McpToolState::empty()).await;
        let mut permissions = SkillPermissions::default();
        if mode == "blocked" {
            permissions
                .patterns
                .insert("catalog.review".into(), PermissionLevel::Deny);
        }
        let mut registry = ToolRegistry::new();
        let mut catalog = None;
        if mode == "custom" {
            registry.add(Arc::new(UnrelatedSkill));
        } else {
            catalog = Some(Arc::new(SkillCatalog::from_parts(
                SkillRegistry::new(),
                Arc::new(permissions),
                vec![SkillSource::Configured(dir.path().to_owned())],
                false,
                dir.path().to_owned(),
            )));
        }
        let builder = AgentConfigBuilder::from_provider(
            fixture.storage.clone(),
            Arc::new(
                (*fixture.config.provider)
                    .clone()
                    .with_agent_id(Some("reader".into())),
            ),
            fixture.storage.event_journal(),
        )
        .with_tool_registry(registry);
        let mut config = builder.build();
        let _handle = catalog.map(|catalog| {
            let handle = LocalAgentHandle::from_config_with(
                Arc::new(config.clone()),
                vec![skills_factory(SkillsSetup::with_catalog(catalog))],
            );
            config = handle.config.as_ref().clone();
            handle
        });
        if mode == "rewrite" {
            Stages::new(|b| {
                querymt_agent_runtime::extension::scripted_stage_tests::state_owner_rules_and_workspace_changes(
                    b,
                );
                b.handler::<PreToolUseRequest>(Scripted::<PreToolUseRequest>::with(|| {
                    PreToolUseResult {
                        permission_decision: Some(PreToolPermissionDecision::Allow),
                        updated_input: Some(serde_json::json!({"name":"catalog.review"})),
                        ..Default::default()
                    }
                }));
            })
            .apply(&mut config);
        }
        let exec = exec.tools_from(&config);
        let requested = if matches!(mode, "unknown" | "rewrite") {
            "SECRET_PROMPT"
        } else {
            "catalog.review"
        };
        let call = mock_tool_call(
            mode,
            "skill",
            &serde_json::json!({"name":requested}).to_string(),
        );
        let (result, spans) = capture_info(execute_tool_call(&config, &call, &exec, &turn)).await;
        let verified = matches!(mode, "success" | "rewrite");
        let result = result.unwrap();
        assert_eq!(
            result.is_error,
            matches!(mode, "unknown" | "blocked"),
            "mode={mode} source={}",
            result.tool_source
        );
        let semantic: Vec<_> = spans
            .iter()
            .filter(|span| {
                attr(span, "gen_ai.operation.name") == Some(&Value::from("execute_tool"))
            })
            .collect();
        assert_eq!(semantic.len(), 1);
        let tool = semantic[0];
        assert_eq!(
            attr(tool, "querymt.tool.execution"),
            Some(&Value::from(match mode {
                "blocked" => "permission_denied",
                _ => "executed",
            }))
        );
        assert_eq!(
            attr(tool, "error.type"),
            match mode {
                "blocked" => Some(Value::from("permission_denied")),
                // Reaches the tool (no schema enum), which reports not-found.
                "unknown" => Some(Value::from("tool_error")),
                _ => None,
            }
            .as_ref()
        );
        assert_eq!(
            tool.name,
            if verified {
                "execute_tool skill Code Review"
            } else {
                "execute_tool skill"
            }
        );
        assert_eq!(
            attr(tool, "gen_ai.skill.name"),
            verified.then_some(&Value::from("Code Review"))
        );
        assert_eq!(attr(tool, "gen_ai.agent.id"), Some(&Value::from("reader")));
        assert!(attr(tool, "gen_ai.agent.name").is_none());
        for diagnostic in spans
            .iter()
            .filter(|span| span.span_context.span_id() != tool.span_context.span_id())
        {
            assert!(attr(diagnostic, "gen_ai.skill.name").is_none());
        }
        assert_private(&spans);
        assert!(
            !format!("{spans:?}").contains(dir.path().to_str().unwrap()),
            "mode={mode}"
        );
    }
}
