//! Tool-call paths that need a delegate: a skill approval raised in a
//! delegate's session is answerable through the planner, and the same for a
//! built protocol target. Moved from `agent/execution/tool_calls.rs`
//! (`mcp_tool_tests`) with the extraction of delegation (task 8.3).

use querymt_agent_core::events::{AgentEventKind, EventEnvelope};
use querymt_agent_runtime::agent::execution::tool_calls::execute_tool_call;
use querymt_agent_runtime::test_utils::mcp_harness::{HarnessOptions, McpHarness};
use querymt_agent_runtime::test_utils::{
    MockLlmProvider, SharedLlmProvider, TestAgent, mock_tool_call,
};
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

/// Task 5.4: a skill approval raised in a delegate's session reaches the
/// shared fanout and can be answered through the planner (quorum) handle.
#[tokio::test]
async fn delegate_skill_approval_is_answerable_through_the_planner() {
    use crate::roster::{AgentRoster, Member, MemberAgent, MemberOrigin, test_roster_on};
    use querymt_agent_runtime::elicitation::{ElicitationAction, ElicitationResponse};
    use querymt_agent_runtime::skills::{SkillCatalog, SkillPermissions};
    use querymt_agent_runtime::test_utils::mcp_harness::ScriptedSkill;

    let harness = McpHarness::start(HarnessOptions {
        skills: Some(vec![ScriptedSkill::new("a", "A")]),
        ..HarnessOptions::default()
    })
    .await;
    let agent =
        TestAgent::with_mock_provider(SharedLlmProvider::new(MockLlmProvider::new(), vec![])).await;
    let mut config = agent.config.as_ref().clone();
    config.skill_catalog = Some(Arc::new(SkillCatalog::from_parts(
        querymt_agent_runtime::skills::SkillRegistry::new(),
        Arc::new(SkillPermissions::default()),
        vec![],
        false,
        std::path::PathBuf::from("."),
    )));
    let delegate = Arc::new(querymt_agent_runtime::agent::LocalAgentHandle::from_config(
        Arc::new(config.clone()),
    ));
    let planner_agent =
        TestAgent::with_mock_provider(SharedLlmProvider::new(MockLlmProvider::new(), vec![])).await;
    let (plugins, _dir) =
        querymt_agent_runtime::test_utils::helpers::empty_plugin_registry().unwrap();
    let roster: Arc<AgentRoster> = test_roster_on(Arc::new(plugins), planner_agent.storage.clone());
    roster
        .add(Member::built(
            crate::test_utils::agent_info("coder"),
            MemberOrigin::Config,
            MemberAgent::Local(delegate.clone()),
        ))
        .unwrap();
    let planner_config = planner_agent.config.as_ref().clone();
    let planner = querymt_agent_runtime::agent::LocalAgentHandle::from_config_with(
        Arc::new(planner_config),
        vec![crate::members::members_factory(roster)],
    );

    let (exec, turn) = agent.turn_with_mcp(harness.tool_state.clone()).await;

    let exec = exec.tools_from(&config);
    let mut events = config.event_sink.fanout().subscribe();
    let call = mock_tool_call("call-9", "skill", r#"{"name":"harness.a"}"#);
    let run = execute_tool_call(&config, &call, &exec, &turn);
    let answer = async {
        let deadline = Duration::from_secs(5);
        let id = loop {
            let envelope = tokio::time::timeout(deadline, events.recv())
                .await
                .expect("approval event within 5s")
                .expect("fanout open");
            if let AgentEventKind::ElicitationRequested {
                elicitation_id,
                message,
                ..
            } = envelope.kind()
            {
                assert!(message.contains("'harness'") && message.contains("'a'"));
                break elicitation_id.clone();
            }
        };
        assert!(id.starts_with("skill-permission-harness.a-"), "{id}");
        let sender =
            querymt_agent_runtime::elicitation::take_pending_elicitation_sender(&planner, &id)
                .await
                .expect("planner finds the delegate's pending approval");
        sender
            .send(ElicitationResponse {
                action: ElicitationAction::Accept,
                content: Some(json!({"selection": "Allow"})),
            })
            .expect("delegate still waiting");
    };
    let (result, ()) = tokio::join!(run, answer);
    let result = result.unwrap();
    assert!(!result.is_error, "{:?}", result.content);
    assert!(
        result
            .content
            .iter()
            .filter_map(|b| b.as_text())
            .any(|t| t.contains("Body of a"))
    );
}

/// A root and a built protocol target on one event stream and one store,
/// as `build_root` wires them. The target is in the root's roster.
struct ProtocolTargetFixture {
    agent: TestAgent,
    root: querymt_agent_runtime::agent::LocalAgentHandle,
    target: Arc<querymt_agent_runtime::agent::LocalAgentHandle>,
    harness: McpHarness,
    _dir: tempfile::TempDir,
}

async fn protocol_target_fixture() -> ProtocolTargetFixture {
    use crate::member::{DelegateBuildParams, MemberBuildSpec, MemberContext, build_local_member};
    use crate::roster::{Member, MemberAgent, MemberOrigin, test_roster_on};
    use querymt_agent_runtime::config::SkillsConfig;
    use querymt_agent_runtime::dotagents::{
        DotagentsLayer, DotagentsSource, DotagentsSubAgentPlan,
    };
    use querymt_agent_runtime::test_utils::mcp_harness::ScriptedSkill;

    let harness = McpHarness::start(HarnessOptions {
        skills: Some(vec![ScriptedSkill::new("a", "A")]),
        ..HarnessOptions::default()
    })
    .await;
    let agent =
        TestAgent::with_mock_provider(SharedLlmProvider::new(MockLlmProvider::new(), vec![])).await;
    let (plugins, dir) =
        querymt_agent_runtime::test_utils::helpers::empty_plugin_registry().unwrap();
    let plugins = Arc::new(plugins);

    let plan = DotagentsSubAgentPlan {
        id: "writer".into(),
        info: crate::test_utils::agent_info("writer"),
        system_prompt: String::new(),
        model: None,
        tools: None,
        mcp_servers: vec![],
        source: DotagentsSource::entry(DotagentsLayer::Workspace, "a.md", "writer"),
        diagnostics: vec![],
    };
    let spec =
        MemberBuildSpec::from_protocol_plan(&plan, Some(&SkillsConfig::default())).expect("lowers");
    let ctx = MemberContext::new(
        DelegateBuildParams {
            plugin_registry: plugins.clone(),
            snapshot_policy: querymt_agent_runtime::agent::core::SnapshotPolicy::None,
            workspace_service: None,
            repository_knowledge: None,
        },
        Default::default(),
        agent.storage.clone(),
        agent.config.event_sink.fanout().clone(),
    );
    let target = build_local_member(&spec, &ctx).expect("target builds");
    assert!(
        Arc::ptr_eq(target.event_fanout(), agent.config.event_sink.fanout()),
        "the target uses the root's event stream"
    );

    let roster = test_roster_on(plugins, agent.storage.clone());
    roster
        .add(Member::built(
            plan.info,
            MemberOrigin::Protocol,
            MemberAgent::Local(target.clone()),
        ))
        .unwrap();
    let root_config = agent.config.as_ref().clone();
    let root = querymt_agent_runtime::agent::LocalAgentHandle::from_config_with(
        Arc::new(root_config),
        vec![crate::members::members_factory(roster)],
    );
    ProtocolTargetFixture {
        agent,
        root,
        target,
        harness,
        _dir: dir,
    }
}

/// Covers agent-delegation / Protocol target skill approval reaches the
/// user.
#[tokio::test]
async fn protocol_target_skill_approval_reaches_the_user() {
    use querymt_agent_runtime::elicitation::{ElicitationAction, ElicitationResponse};

    let fx = protocol_target_fixture().await;
    let config = fx.target.config.clone();
    let (exec, turn) = fx.agent.turn_with_mcp(fx.harness.tool_state.clone()).await;
    let exec = exec.tools_from(&config);
    let mut events = fx.agent.config.event_sink.fanout().subscribe();
    let call = mock_tool_call("call-p", "skill", r#"{"name":"harness.a"}"#);
    let run = execute_tool_call(&config, &call, &exec, &turn);
    let answer = async {
        // The request reaches the stream the parent's client reads.
        let (id, schema) = loop {
            let envelope = tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await
                .expect("approval event within 5s")
                .expect("fanout open");
            if let AgentEventKind::ElicitationRequested {
                elicitation_id,
                requested_schema,
                ..
            } = envelope.kind()
            {
                break (elicitation_id.clone(), requested_schema.to_string());
            }
        };
        assert!(id.starts_with("skill-permission-harness.a-"), "{id}");
        for label in ["Allow", "Allow for this session", "Deny"] {
            assert!(schema.contains(label), "missing `{label}` in {schema}");
        }
        // The user's answer, given through the root, reaches the target.
        let resolution = querymt_agent_runtime::elicitation::resolve_elicitation_from_connection(
            &fx.root,
            Some(&exec.session_id),
            &id,
            "conn",
            ElicitationResponse {
                action: ElicitationAction::Accept,
                content: Some(json!({"selection": "Allow"})),
            },
        )
        .await
        .expect("answer accepted");
        assert_eq!(
            resolution,
            querymt_agent_runtime::elicitation::ElicitationResolution::Resolved
        );
    };
    let (result, ()) = tokio::join!(run, answer);
    let result = result.unwrap();
    assert!(!result.is_error, "{:?}", result.content);
    assert!(
        result
            .content
            .iter()
            .filter_map(|b| b.as_text())
            .any(|t| t.contains("Body of a")),
        "the skill loaded after the answer"
    );
}

/// Covers agent-delegation / Protocol target tool permission request
/// reaches the user.
#[tokio::test]
async fn protocol_target_tool_permission_request_reaches_the_user() {
    use querymt_agent_runtime::elicitation::ElicitationResponse;

    let fx = protocol_target_fixture().await;
    let mut config = fx.target.config.as_ref().clone();
    config.permissions = querymt_agent_runtime::config::Permissions::new()
        .always_ask(["read_tool".parse().unwrap()])
        .timeout(Duration::from_secs(10));
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("note.txt");
    std::fs::write(&file, "hello").unwrap();
    let (exec, turn) = fx.agent.turn_in(dir.path().to_path_buf()).await;
    let exec = exec.tools_from(&config);
    let mut events = fx.agent.config.event_sink.fanout().subscribe();
    let call = mock_tool_call(
        "call-q",
        "read_tool",
        &json!({"path": file.display().to_string()}).to_string(),
    );
    let run = execute_tool_call(&config, &call, &exec, &turn);
    let answer = async {
        let id = loop {
            let envelope = tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await
                .expect("permission event within 5s")
                .expect("fanout open");
            if let AgentEventKind::PermissionRequested {
                permission_id,
                tool_name,
                ..
            } = envelope.kind()
            {
                assert_eq!(tool_name, "read_tool");
                break permission_id.clone();
            }
        };
        let resolution = querymt_agent_runtime::elicitation::resolve_elicitation_from_connection(
            &fx.root,
            Some(&exec.session_id),
            &id,
            "conn",
            ElicitationResponse::permission_selected("allow_once"),
        )
        .await
        .expect("answer accepted");
        assert_eq!(
            resolution,
            querymt_agent_runtime::elicitation::ElicitationResolution::Resolved
        );
        id
    };
    let (result, id) = tokio::join!(run, answer);
    let result = result.unwrap();
    assert!(
        !result.is_error,
        "the decision was applied: {:?}",
        result.content
    );
    // The decision is on the stream too.
    let granted = collect(&mut events, Duration::from_millis(200)).await;
    assert!(granted.iter().any(|e| matches!(
        e.kind(),
        AgentEventKind::PermissionGranted { permission_id, granted: true } if *permission_id == id
    )));
}
