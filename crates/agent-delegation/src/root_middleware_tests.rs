//! What `build_root` assembles as drivers, pinned before the built-in
//! middleware leave the kernel (task 8.8, DEV-128 point 2, DEV-149 root point
//! 7): the order of the step limit, the configured entry and the three
//! defaults, and the order of errors (a bad delegate before a bad root entry).
//! These pass unchanged after every later step of 8.8.

use super::member::{DelegateBuildParams, MemberBuildSpec};
use super::root::{RootParts, build_root};
use querymt::LLMParams;
use querymt_agent_config::config::MiddlewareEntry;
use querymt_agent_core::config::execution::SnapshotPolicy;
use querymt_agent_kernel::agent::AgentRuntime;
use querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder;
use querymt_agent_kernel::extension::{PeerRouting, RoutingTable};
use querymt_agent_kernel::middleware::MiddlewareRegistry;
use querymt_agent_kernel::session::sqlite_storage::SqliteStorage;
use querymt_agent_kernel::test_utils::{
    MockLlmProvider, SharedLlmProvider, TestProviderFactory, mock_plugin_registry,
};
use querymt_agent_middleware::{member_factory, middleware_table};
use std::sync::Arc;

/// The real table and member installer for delegation's own tests that build
/// roots and members through the fixtures (the dev-dependency on
/// `querymt-agent-middleware`, DEV-160).
pub(crate) fn real_middleware() -> crate::root_fixtures::MiddlewareParts {
    let table = Arc::new(middleware_table());
    crate::root_fixtures::MiddlewareParts {
        member_installer: member_factory(table.clone()),
        table,
    }
}

fn entry(kind: &str) -> MiddlewareEntry {
    MiddlewareEntry {
        middleware_type: kind.into(),
        config: serde_json::json!({}),
    }
}

/// A root over a mock provider, with `root_entries` and the step limit
/// `max_steps`; when `member_entries` is set it has the configured delegate
/// `helper` with those entries.
async fn build(
    max_steps: Option<usize>,
    root_entries: Vec<MiddlewareEntry>,
    member_entries: Option<Vec<MiddlewareEntry>>,
) -> (anyhow::Result<Arc<AgentRuntime>>, tempfile::TempDir) {
    build_with(
        Arc::new(middleware_table()),
        max_steps,
        root_entries,
        member_entries,
    )
    .await
}

/// [`build`] over a given table, which the root's assembly reads and the
/// members' installer holds.
async fn build_with(
    table: Arc<MiddlewareRegistry>,
    max_steps: Option<usize>,
    root_entries: Vec<MiddlewareEntry>,
    member_entries: Option<Vec<MiddlewareEntry>>,
) -> (anyhow::Result<Arc<AgentRuntime>>, tempfile::TempDir) {
    build_routed(table, max_steps, root_entries, member_entries, None).await
}

/// [`build_with`] with the mesh's peer routing.
async fn build_routed(
    table: Arc<MiddlewareRegistry>,
    max_steps: Option<usize>,
    root_entries: Vec<MiddlewareEntry>,
    member_entries: Option<Vec<MiddlewareEntry>>,
    peer_routing: Option<PeerRouting>,
) -> (anyhow::Result<Arc<AgentRuntime>>, tempfile::TempDir) {
    let factory = Arc::new(TestProviderFactory::new(SharedLlmProvider::new(
        MockLlmProvider::new(),
        vec![],
    )));
    let (registry, dir) = mock_plugin_registry(factory).expect("plugin registry");
    let registry = Arc::new(registry);
    let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
    let llm = LLMParams::new().provider("mock").model("mock-model");
    let mut builder = AgentConfigBuilder::new(registry.clone(), storage, llm.clone());
    if let Some(max_steps) = max_steps {
        builder = builder.with_max_steps(max_steps);
    }
    let members = member_entries
        .map(|entries| {
            let mut spec =
                MemberBuildSpec::new(super::roster::AgentId::try_from("helper").unwrap());
            spec.llm_config = Some(llm);
            spec.middleware = entries;
            vec![spec]
        })
        .unwrap_or_default();
    let built = build_root(
        builder,
        RootParts {
            enabled: true,
            settings: Default::default(),
            profile_id: None,
            cwd: None,
            members,
            member_params: DelegateBuildParams {
                plugin_registry: registry,
                snapshot_policy: SnapshotPolicy::None,
                workspace_service: None,
                repository_knowledge: None,
            },
            preregistered: vec![],
            protocol_plans: None,
            skills: None,
            middleware_factories: vec![],
            middleware_entries: root_entries,
            middleware_table: table.clone(),
            leading: vec![],
            extensions: vec![member_factory(table)],
            peer_routing,
        },
    )
    .await;
    (built, dir)
}

fn names(runtime: &AgentRuntime) -> Vec<&'static str> {
    runtime
        .config
        .middleware_drivers
        .iter()
        .map(|driver| driver.name())
        .collect()
}

const ENTRY: &str = "DedupCheckMiddleware";
const DEFAULTS: [&str; 3] = [
    "ContextMiddleware",
    "OutputLimitRecoveryMiddleware",
    "ParallelEditGuard",
];

#[tokio::test]
async fn root_drivers_are_the_step_limit_the_entry_and_the_three_defaults_in_order() {
    let (root, _dir) = build(Some(7), vec![entry("dedup_check")], None).await;
    let root = root.expect("root builds");

    assert_eq!(
        names(&root),
        [ENTRY, DEFAULTS[0], DEFAULTS[1], DEFAULTS[2]],
        "the entry first, then context, recovery and the guard"
    );
    assert_eq!(root.config.max_steps, Some(7));
    // The step limit is the first driver of the chain, ahead of the entry.
    let chain = root.config.create_driver();
    assert_eq!(chain.len(), 5);
    assert_eq!(chain.limits().expect("limits").max_steps, Some(7));
}

/// The step limit comes before every configured driver: with a `limits` entry
/// of its own, the chain's limits are the step limit's (the first driver that
/// reports a limit wins).
#[tokio::test]
async fn the_step_limit_comes_before_a_limits_entry() {
    let limits_entry = MiddlewareEntry {
        middleware_type: "limits".into(),
        config: serde_json::json!({"max_steps": 3}),
    };
    let (root, _dir) = build(Some(7), vec![limits_entry], None).await;
    let root = root.expect("root builds");

    assert_eq!(
        names(&root),
        ["LimitsMiddleware", DEFAULTS[0], DEFAULTS[1], DEFAULTS[2]]
    );
    let chain = root.config.create_driver();
    assert_eq!(chain.len(), 5);
    assert_eq!(chain.limits().expect("limits").max_steps, Some(7));
}

#[tokio::test]
async fn root_without_a_step_limit_has_no_limits_driver() {
    let (root, _dir) = build(None, vec![], None).await;
    let root = root.expect("root builds");

    assert_eq!(names(&root), DEFAULTS);
    assert_eq!(root.config.max_steps, None);
    assert_eq!(root.config.create_driver().len(), 3);
}

#[tokio::test]
async fn a_member_has_its_entry_and_the_three_defaults_in_order() {
    let (root, _dir) = build(Some(7), vec![], Some(vec![entry("dedup_check")])).await;
    let root = root.expect("root builds");
    let member = crate::delegation_loop_fixtures::delegate_of(&root, "helper");

    assert_eq!(
        names(&member),
        [ENTRY, DEFAULTS[0], DEFAULTS[1], DEFAULTS[2]]
    );
    // A member does not inherit the root's step limit.
    assert_eq!(member.config.max_steps, None);
}

#[tokio::test]
async fn a_bad_delegate_is_reported_before_a_bad_root_entry() {
    let (built, _dir) = build(
        None,
        vec![entry("bad_root_entry")],
        Some(vec![entry("bad_delegate_entry")]),
    )
    .await;
    let text = format!("{:#}", built.err().expect("the build fails"));

    assert!(text.contains("delegate 'helper'"), "{text}");
    assert!(
        text.contains("unknown middleware type: bad_delegate_entry"),
        "{text}"
    );
    assert!(!text.contains("bad_root_entry"), "{text}");
}

#[tokio::test]
async fn a_bad_root_entry_is_reported_when_the_delegates_are_good() {
    let (built, _dir) = build(None, vec![entry("bad_root_entry")], Some(vec![])).await;
    let text = format!("{:#}", built.err().expect("the build fails"));

    assert!(text.contains("middleware 'bad_root_entry'"), "{text}");
    assert!(
        text.contains("unknown middleware type: bad_root_entry"),
        "{text}"
    );
    assert!(!text.contains("delegate 'helper'"), "{text}");
}

#[tokio::test]
async fn a_bad_root_entry_without_delegates_fails_the_build_with_the_same_text() {
    let (built, _dir) = build(None, vec![entry("bad_root_entry")], None).await;
    let text = format!("{:#}", built.err().expect("the build fails"));

    assert!(text.contains("middleware 'bad_root_entry'"), "{text}");
    assert!(
        text.contains("unknown middleware type: bad_root_entry"),
        "{text}"
    );
}

/// A `max_steps` that no driver of the chain enforces is refused, with a text
/// that names no package type (DEV-128 point 5, the user's answer on
/// `max_steps`); with the table's step limit, or without `max_steps`, the
/// same build succeeds.
#[tokio::test]
async fn a_root_whose_max_steps_nothing_enforces_is_refused() {
    let empty = || Arc::new(MiddlewareRegistry::empty());

    let (built, _dir) = build_with(empty(), Some(7), vec![], None).await;
    let text = format!("{:#}", built.err().expect("the build is refused"));
    assert_eq!(
        text,
        "max_steps is set to 7 but no driver in the middleware chain enforces a step limit"
    );

    let (built, _dir) = build_with(empty(), None, vec![], None).await;
    assert!(built.is_ok(), "no max_steps, nothing to enforce");
    let (built, _dir) = build(Some(7), vec![], None).await;
    assert!(built.is_ok(), "the table's step limit enforces it");
}

/// A runtime built without the table has no defaults and no named factories
/// (deviations.md DEV-149, root point 6): an entry of a built-in type fails
/// as an unknown type, and without entries the chain is empty.
#[tokio::test]
async fn a_root_built_without_the_table_has_no_defaults_and_no_named_factories() {
    let empty = || Arc::new(MiddlewareRegistry::empty());

    let (built, _dir) = build_with(empty(), None, vec![entry("dedup_check")], None).await;
    let text = format!("{:#}", built.err().expect("the build fails"));
    assert!(text.contains("middleware 'dedup_check'"), "{text}");
    assert!(
        text.contains("unknown middleware type: dedup_check"),
        "{text}"
    );

    let (root, _dir) = build_with(empty(), None, vec![], None).await;
    let root = root.expect("a root without entries builds");
    assert!(names(&root).is_empty(), "{:?}", names(&root));
}

/// A tool the mesh contributes through peer routing (finding: its name was
/// missing from the hand-kept list, so its metrics said `other`).
struct PeerTool;

#[async_trait::async_trait]
impl querymt_agent_services::tools::Tool for PeerTool {
    fn name(&self) -> &str {
        "peer_tool_registered_by_build_root"
    }
    fn definition(&self) -> querymt::chat::Tool {
        querymt::chat::Tool {
            tool_type: "function".into(),
            function: querymt::chat::FunctionTool {
                name: self.name().into(),
                description: String::new(),
                parameters: serde_json::json!({"type": "object"}),
                strict: None,
            },
        }
    }
    async fn call(
        &self,
        _args: serde_json::Value,
        _ctx: &dyn querymt_agent_services::tools::ToolContext,
    ) -> Result<Vec<querymt::chat::ToolResultPart>, querymt_agent_services::tools::ToolError> {
        Ok(vec![])
    }
}

struct NoPeers;

impl RoutingTable for NoPeers {
    fn resolved_provider_node(&self, _agent_id: &str) -> Option<String> {
        None
    }
}

/// `build_root` registers the names of QueryMT's own tools for telemetry
/// scrubbing, from their definitions: built-ins, `delegate`, `skill`, the
/// repository tools and the mesh's peer routing tools. Nothing else.
#[tokio::test]
async fn build_root_registers_querymt_tool_names_for_telemetry() {
    let routing = PeerRouting {
        table: Arc::new(NoPeers),
        tools: vec![Arc::new(PeerTool)],
    };
    let (built, _dir) = build_routed(
        Arc::new(middleware_table()),
        None,
        vec![],
        None,
        Some(routing),
    )
    .await;
    built.expect("the root builds");
    for name in [
        "shell",
        "read_tool",
        "delegate",
        "skill",
        "repo_knowledge_get",
        "peer_tool_registered_by_build_root",
    ] {
        assert!(
            querymt_telemetry_scrub::is_registered_tool(name),
            "{name} is not registered"
        );
    }
    assert!(!querymt_telemetry_scrub::is_registered_tool(
        "my-company-mcp__query"
    ));
}
