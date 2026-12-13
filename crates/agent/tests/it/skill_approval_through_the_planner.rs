//! A skill approval raised in a delegate's session reaches the shared fanout
//! and can be answered through the planner (quorum) handle. Moved from
//! `querymt-agent-delegation`'s `mcp_tool_tests.rs` with the skills extension
//! (task 7.4a): the test needs the real skills code, a turn and a roster. The
//! catalog is installed by the skills extension's factory.

use querymt_agent_core::events::AgentEventKind;
use querymt_agent_delegation::roster::{
    AgentRoster, Member, MemberAgent, MemberOrigin, test_roster_on,
};
use querymt_agent_runtime::agent::LocalAgentHandle;
use querymt_agent_runtime::agent::execution::tool_calls::execute_tool_call;
use querymt_agent_runtime::elicitation::{ElicitationAction, ElicitationResponse};
use querymt_agent_runtime::skills::extension::{SkillsSetup, factory as skills_factory};
use querymt_agent_runtime::skills::{SkillCatalog, SkillPermissions};
use querymt_agent_runtime::test_utils::mcp_harness::{HarnessOptions, McpHarness, ScriptedSkill};
use querymt_agent_runtime::test_utils::{
    MockLlmProvider, SharedLlmProvider, TestAgent, mock_tool_call,
};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

/// Task 5.4: a skill approval raised in a delegate's session reaches the
/// shared fanout and can be answered through the planner (quorum) handle.
#[tokio::test]
async fn delegate_skill_approval_is_answerable_through_the_planner() {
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
    let delegate = Arc::new(LocalAgentHandle::from_config_with(
        Arc::new(agent.config.as_ref().clone()),
        vec![skills_factory(SkillsSetup::with_catalog(catalog))],
    ));
    let config = delegate.config.as_ref().clone();
    let planner_agent =
        TestAgent::with_mock_provider(SharedLlmProvider::new(MockLlmProvider::new(), vec![])).await;
    let (plugins, _dir) =
        querymt_agent_runtime::test_utils::helpers::empty_plugin_registry().unwrap();
    let roster: Arc<AgentRoster> = test_roster_on(Arc::new(plugins), planner_agent.storage.clone());
    roster
        .add(Member::built(
            querymt_agent_delegation::test_utils::agent_info("coder"),
            MemberOrigin::Config,
            MemberAgent::Local(delegate.clone()),
        ))
        .unwrap();
    let planner_config = planner_agent.config.as_ref().clone();
    let planner = LocalAgentHandle::from_config_with(
        Arc::new(planner_config),
        vec![querymt_agent_delegation::members::members_factory(roster)],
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
