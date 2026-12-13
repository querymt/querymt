//! What the skills give a member built from a plan, and the skill approval of
//! a built protocol target. Moved from `querymt-agent-delegation`
//! (`member_tests.rs`, `mcp_tool_tests.rs`) with the extraction of the skills
//! (task 8.4): delegation does not depend on the skills package, so a member
//! gets the skills' installer (`skills::extension::member_installer`) here,
//! through `build_member_with_installers_for_tests`, which is what a
//! standalone roster's members got before. Names and assertions are the moved
//! tests'.

use querymt_agent_core::dotagents::layer::{DotagentsLayer, DotagentsSource};
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_delegation::AgentInfo;
use querymt_agent_delegation::member::{
    DelegateBuildParams, MemberBuildSpec, build_member_with_installers_for_tests,
};
use querymt_agent_runtime::agent::LocalAgentHandle;
use querymt_agent_runtime::agent::execution::tool_calls::execute_tool_call;
use querymt_agent_runtime::config::{DotagentsSubAgentPlan, SkillsConfig};
use querymt_agent_runtime::session::sqlite_storage::SqliteStorage;
use querymt_agent_runtime::test_utils::mcp_harness::{HarnessOptions, McpHarness, ScriptedSkill};
use querymt_agent_runtime::test_utils::{
    MockLlmProvider, SharedLlmProvider, TestAgent, mock_tool_call,
};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

fn plan(id: &str, tools: Option<Vec<&str>>) -> DotagentsSubAgentPlan {
    DotagentsSubAgentPlan {
        id: id.into(),
        info: AgentInfo {
            isolation: Default::default(),
            id: querymt_agent_delegation::roster::AgentId::try_from(id).unwrap(),
            name: id.into(),
            description: "d".into(),
            capabilities: vec![],
            required_capabilities: vec![],
            meta: None,
        },
        system_prompt: String::new(),
        model: None,
        tools: tools.map(|t| t.into_iter().map(String::from).collect()),
        mcp_servers: vec![],
        source: DotagentsSource::entry(DotagentsLayer::Workspace, "a.md", id),
        diagnostics: vec![],
    }
}

/// What a member is built on: its parameters, storage and event stream.
type Parts = (
    DelegateBuildParams,
    Arc<dyn querymt_agent_runtime::session::backend::StorageBackend>,
    Arc<querymt_agent_services::event_fanout::EventFanout>,
);

async fn ctx_for(skills: Option<SkillsConfig>) -> (Parts, Option<SkillsConfig>, tempfile::TempDir) {
    let (registry, dir) =
        querymt_agent_runtime::test_utils::helpers::empty_plugin_registry().unwrap();
    let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
    let params = DelegateBuildParams {
        plugin_registry: Arc::new(registry),
        snapshot_policy: querymt_agent_runtime::agent::core::SnapshotPolicy::None,
        workspace_service: None,
        repository_knowledge: None,
    };
    let fanout = Arc::new(querymt_agent_services::event_fanout::EventFanout::new());
    ((params, storage, fanout), skills, dir)
}

fn build(parts: &Parts, spec: &MemberBuildSpec) -> Arc<LocalAgentHandle> {
    build_member_with_installers_for_tests(
        spec,
        parts.0.clone(),
        parts.1.clone(),
        parts.2.clone(),
        &[querymt_agent_skills::extension::member_installer(
            ".".into(),
        )],
    )
    .expect("target is created")
}

fn handle_of(
    f: &(Parts, Option<SkillsConfig>, tempfile::TempDir),
    plan: &DotagentsSubAgentPlan,
) -> Arc<LocalAgentHandle> {
    let spec = MemberBuildSpec::from_protocol_plan(plan, f.1.as_ref()).expect("lowers");
    build(&f.0, &spec)
}

fn catalog_of(h: &LocalAgentHandle) -> Option<Arc<querymt_agent_skills::SkillCatalog>> {
    h.runtime_state()
        .get::<querymt_agent_skills::extension::SkillsState>()
        .and_then(|state| state.catalog.clone())
}

#[tokio::test]
async fn unrestricted_target_offers_skills() {
    let f = ctx_for(Some(SkillsConfig::default())).await;
    for tools in [None, Some(vec![]), Some(vec!["skill", "read_tool"])] {
        let h = handle_of(&f, &plan("t", tools.clone()));
        assert!(catalog_of(&h).is_some(), "catalog for {tools:?}");
    }
}

#[tokio::test]
async fn restricted_target_without_skill_gets_no_catalog() {
    let f = ctx_for(Some(SkillsConfig::default())).await;
    let h = handle_of(&f, &plan("t", Some(vec!["read_tool"])));
    assert!(catalog_of(&h).is_none());
}

#[tokio::test]
async fn parent_without_skills_yields_no_catalog() {
    let f = ctx_for(None).await;
    assert!(catalog_of(&handle_of(&f, &plan("t", None))).is_none());
    let disabled = SkillsConfig {
        enabled: false,
        ..SkillsConfig::default()
    };
    let f = ctx_for(Some(disabled)).await;
    assert!(catalog_of(&handle_of(&f, &plan("t", None))).is_none());
}

#[tokio::test]
async fn quorum_style_target_applies_the_registering_permissions() {
    let mut skills = SkillsConfig::default();
    skills.permissions.patterns.insert(
        "docs.*".into(),
        querymt_agent_skills::PermissionLevel::Allow,
    );
    let f = ctx_for(Some(skills)).await;
    let catalog = catalog_of(&handle_of(&f, &plan("t", None))).unwrap();
    assert_eq!(
        catalog.permissions().check_mcp("docs", "x"),
        querymt_agent_skills::PermissionLevel::Allow
    );
    assert_eq!(
        catalog.permissions().check_mcp("ops", "x"),
        querymt_agent_skills::PermissionLevel::Ask
    );
}

/// A root and a built protocol target on one event stream and one store, as
/// `build_root` wires them. The target is in the root's roster.
struct ProtocolTargetFixture {
    agent: TestAgent,
    root: LocalAgentHandle,
    target: Arc<LocalAgentHandle>,
    harness: McpHarness,
    _dir: tempfile::TempDir,
}

async fn protocol_target_fixture() -> ProtocolTargetFixture {
    use querymt_agent_delegation::roster::{Member, MemberAgent, MemberOrigin, test_roster_on};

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
        info: querymt_agent_delegation::test_utils::agent_info("writer"),
        system_prompt: String::new(),
        model: None,
        tools: None,
        mcp_servers: vec![],
        source: DotagentsSource::entry(DotagentsLayer::Workspace, "a.md", "writer"),
        diagnostics: vec![],
    };
    let spec =
        MemberBuildSpec::from_protocol_plan(&plan, Some(&SkillsConfig::default())).expect("lowers");
    let parts: Parts = (
        DelegateBuildParams {
            plugin_registry: plugins.clone(),
            snapshot_policy: querymt_agent_runtime::agent::core::SnapshotPolicy::None,
            workspace_service: None,
            repository_knowledge: None,
        },
        agent.storage.clone(),
        agent.config.event_sink.fanout().clone(),
    );
    let target = build(&parts, &spec);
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
    let root = LocalAgentHandle::from_config_with(
        Arc::new(root_config),
        vec![querymt_agent_delegation::members::members_factory(roster)],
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
