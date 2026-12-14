//! Fixtures of the `build_root` tests: roots over a mock provider, shared with the
//! packages that test their own delegation seams against a real root.

use super::member::{DelegateBuildParams, MemberBuildSpec};
use super::root::{RootParts, build_root};
use querymt::LLMParams;
use querymt_agent_runtime::agent::AgentRuntime;
use querymt_agent_runtime::agent::agent_config_builder::AgentConfigBuilder;
use querymt_agent_runtime::agent::core::SnapshotPolicy;
use querymt_agent_runtime::config::ToolSpec;
use querymt_agent_runtime::session::sqlite_storage::SqliteStorage;
use querymt_agent_runtime::test_utils::{
    MockLlmProvider, SharedLlmProvider, TestProviderFactory, mock_plugin_registry,
};
use std::sync::Arc;

/// What a root of these fixtures is built with from the middleware package
/// (deviations.md DEV-160): the table of the built-in middleware, and the
/// factory of the extension that installs the table's drivers into members
/// (`querymt_agent_middleware::member_factory(table)`). Delegation does not
/// depend on the package, so the callers pass both: `crates/agent` from its
/// dependency, delegation's own tests from [`real_middleware`].
pub struct MiddlewareParts {
    /// The table the root's drivers are assembled from.
    pub table: Arc<querymt_agent_runtime::middleware::MiddlewareRegistry>,
    /// The member installer over the same table.
    pub member_installer: querymt_agent_runtime::extension::ExtensionFactory,
}

/// The real table and member installer, for delegation's own tests (the
/// dev-dependency on `querymt-agent-middleware`, DEV-160).
#[cfg(test)]
pub(crate) fn real_middleware() -> MiddlewareParts {
    let table = Arc::new(querymt_agent_middleware::middleware_table());
    MiddlewareParts {
        member_installer: querymt_agent_middleware::member_factory(table.clone()),
        table,
    }
}

/// A root with one member `helper`, whose `tools` selection is `tools`.
#[cfg(test)]
pub(crate) async fn root_with_member(tools: &[&str]) -> (Arc<AgentRuntime>, tempfile::TempDir) {
    root_with_member_and_plans(tools, None).await
}

#[cfg(test)]
pub(crate) async fn root_with_member_and_plans(
    tools: &[&str],
    protocol_plans: Option<querymt_agent_runtime::config::DotagentsSubAgentPlans>,
) -> (Arc<AgentRuntime>, tempfile::TempDir) {
    root_with_members(tools, protocol_plans, vec![]).await
}

/// Like [`root_with_member_and_plans`], with members that already exist
/// (remote agents) registered first.
#[cfg(test)]
pub(crate) async fn root_with_members(
    tools: &[&str],
    protocol_plans: Option<querymt_agent_runtime::config::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
) -> (Arc<AgentRuntime>, tempfile::TempDir) {
    let (root, dir, _storage) =
        root_with_members_and_storage(tools, protocol_plans, preregistered).await;
    (root, dir)
}

/// Like [`root_with_members`], also returning the root's storage.
#[cfg(test)]
pub(crate) async fn root_with_members_and_storage(
    tools: &[&str],
    protocol_plans: Option<querymt_agent_runtime::config::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
) -> (Arc<AgentRuntime>, tempfile::TempDir, Arc<SqliteStorage>) {
    root_over(
        MockLlmProvider::new(),
        tools,
        protocol_plans,
        preregistered,
        true,
        real_middleware(),
    )
    .await
}

/// A root whose members and root share `mock`; `helper` adds the configured
/// member `helper`. `middleware` is the table and member installer the root is
/// built with.
pub(crate) async fn root_over(
    mock: MockLlmProvider,
    tools: &[&str],
    protocol_plans: Option<querymt_agent_runtime::config::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
    helper: bool,
    middleware: MiddlewareParts,
) -> (Arc<AgentRuntime>, tempfile::TempDir, Arc<SqliteStorage>) {
    root_over_parts(
        mock,
        tools,
        protocol_plans,
        preregistered,
        helper,
        querymt_agent_runtime::template::TemplateVars::default(),
        None,
        middleware,
    )
    .await
}

/// [`root_over`] for a root that declares template `vars` (`[agent.vars]`).
pub(crate) async fn root_over_with_vars(
    mock: MockLlmProvider,
    tools: &[&str],
    protocol_plans: Option<querymt_agent_runtime::config::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
    helper: bool,
    template_vars: querymt_agent_runtime::template::TemplateVars,
    middleware: MiddlewareParts,
) -> (Arc<AgentRuntime>, tempfile::TempDir, Arc<SqliteStorage>) {
    root_over_parts(
        mock,
        tools,
        protocol_plans,
        preregistered,
        helper,
        template_vars,
        None,
        middleware,
    )
    .await
}

/// [`root_over`] for a runtime whose repository knowledge is `knowledge`.
pub(crate) async fn root_over_knowledge(
    mock: MockLlmProvider,
    tools: &[&str],
    protocol_plans: Option<querymt_agent_runtime::config::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
    helper: bool,
    knowledge: Option<
        Arc<querymt_agent_runtime::knowledge::repository::RepositoryKnowledgeRegistry>,
    >,
    middleware: MiddlewareParts,
) -> (Arc<AgentRuntime>, tempfile::TempDir, Arc<SqliteStorage>) {
    root_over_parts(
        mock,
        tools,
        protocol_plans,
        preregistered,
        helper,
        querymt_agent_runtime::template::TemplateVars::default(),
        knowledge,
        middleware,
    )
    .await
}

/// [`root_over`] with the root's template `vars` and repository `knowledge`.
pub(crate) async fn root_over_parts(
    mock: MockLlmProvider,
    tools: &[&str],
    protocol_plans: Option<querymt_agent_runtime::config::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
    helper: bool,
    template_vars: querymt_agent_runtime::template::TemplateVars,
    knowledge: Option<
        Arc<querymt_agent_runtime::knowledge::repository::RepositoryKnowledgeRegistry>,
    >,
    middleware: MiddlewareParts,
) -> (Arc<AgentRuntime>, tempfile::TempDir, Arc<SqliteStorage>) {
    root_over_parts_with(
        mock,
        tools,
        protocol_plans,
        preregistered,
        helper,
        template_vars,
        knowledge,
        vec![],
        middleware,
    )
    .await
}

/// `root_over` for a composition: the root is composed with `extensions`,
/// and the members built by delegation with what their installers add.
pub async fn root_over_with_extensions(
    extensions: Vec<querymt_agent_runtime::extension::ExtensionFactory>,
    mock: MockLlmProvider,
    tools: &[&str],
    protocol_plans: Option<querymt_agent_runtime::config::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
    helper: bool,
    middleware: MiddlewareParts,
) -> (Arc<AgentRuntime>, tempfile::TempDir, Arc<SqliteStorage>) {
    root_over_parts_with(
        mock,
        tools,
        protocol_plans,
        preregistered,
        helper,
        querymt_agent_runtime::template::TemplateVars::default(),
        None,
        extensions,
        middleware,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn root_over_parts_with(
    mock: MockLlmProvider,
    tools: &[&str],
    protocol_plans: Option<querymt_agent_runtime::config::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
    helper: bool,
    template_vars: querymt_agent_runtime::template::TemplateVars,
    knowledge: Option<
        Arc<querymt_agent_runtime::knowledge::repository::RepositoryKnowledgeRegistry>,
    >,
    extensions: Vec<querymt_agent_runtime::extension::ExtensionFactory>,
    middleware: MiddlewareParts,
) -> (Arc<AgentRuntime>, tempfile::TempDir, Arc<SqliteStorage>) {
    root_over_parts_with_stages(
        mock,
        tools,
        protocol_plans,
        preregistered,
        helper,
        template_vars,
        knowledge,
        extensions,
        querymt_agent_runtime::extension::scripted_stage_tests::Stages::none(),
        middleware,
    )
    .await
}

/// Like [`root_over_parts_with`], with scripted stage handlers on the root.
/// The root's extensions are started, as the composition root starts them.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn root_over_parts_with_stages(
    mock: MockLlmProvider,
    tools: &[&str],
    protocol_plans: Option<querymt_agent_runtime::config::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
    helper: bool,
    template_vars: querymt_agent_runtime::template::TemplateVars,
    knowledge: Option<
        Arc<querymt_agent_runtime::knowledge::repository::RepositoryKnowledgeRegistry>,
    >,
    extensions: Vec<querymt_agent_runtime::extension::ExtensionFactory>,
    stages: querymt_agent_runtime::extension::scripted_stage_tests::Stages,
    middleware: MiddlewareParts,
) -> (Arc<AgentRuntime>, tempfile::TempDir, Arc<SqliteStorage>) {
    let built = unstarted_root_over_parts_with_stages(
        mock,
        tools,
        protocol_plans,
        preregistered,
        helper,
        template_vars,
        knowledge,
        extensions,
        stages,
        middleware,
    )
    .await;
    // The delegation service starts with the runtime's extensions.
    built.0.start_extensions().await.expect("extensions start");
    built
}

/// The root as `build_root` returns it: its extensions are not started, so
/// it has no delegation service (deviations.md DEV-97).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn unstarted_root_over_parts_with_stages(
    mock: MockLlmProvider,
    tools: &[&str],
    protocol_plans: Option<querymt_agent_runtime::config::DotagentsSubAgentPlans>,
    preregistered: Vec<super::roster::Member>,
    helper: bool,
    template_vars: querymt_agent_runtime::template::TemplateVars,
    knowledge: Option<
        Arc<querymt_agent_runtime::knowledge::repository::RepositoryKnowledgeRegistry>,
    >,
    mut extensions: Vec<querymt_agent_runtime::extension::ExtensionFactory>,
    stages: querymt_agent_runtime::extension::scripted_stage_tests::Stages,
    middleware: MiddlewareParts,
) -> (Arc<AgentRuntime>, tempfile::TempDir, Arc<SqliteStorage>) {
    extensions.extend(stages.factories());
    // The composition root lists the middleware's member installer, built
    // from the table (task 8.8); both are the caller's.
    let MiddlewareParts {
        table,
        member_installer,
    } = middleware;
    extensions.push(member_installer);
    let factory = Arc::new(TestProviderFactory::new(SharedLlmProvider::new(
        mock,
        vec![],
    )));
    let (registry, dir) = mock_plugin_registry(factory).expect("plugin registry");
    let registry = Arc::new(registry);
    let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());

    let llm = LLMParams::new().provider("mock").model("mock-model");
    let retrieval_usable = Arc::<std::sync::atomic::AtomicUsize>::default();
    let mut builder = AgentConfigBuilder::new(registry.clone(), storage.clone(), llm.clone())
        .with_template_vars(template_vars)
        .with_repository_knowledge(knowledge.clone())
        .with_repository_retrieval_marker(retrieval_usable);
    if !tools.is_empty() {
        let specs: Vec<ToolSpec> = tools.iter().map(|t| t.parse().unwrap()).collect();
        builder = builder.with_allowed_tools(specs);
    }

    let members = if helper {
        let mut spec = MemberBuildSpec::new(super::roster::AgentId::try_from("helper").unwrap());
        spec.llm_config = Some(llm);
        vec![spec]
    } else {
        vec![]
    };
    let root = build_root(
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
                repository_knowledge: knowledge,
            },
            preregistered,
            protocol_plans,
            skills: None,
            middleware_factories: vec![],
            middleware_entries: vec![],
            middleware_table: table,
            extensions,
            peer_routing: None,
        },
    )
    .await
    .expect("root builds");
    (root, dir, storage)
}

pub fn protocol_plans(id: &str) -> querymt_agent_runtime::config::DotagentsSubAgentPlans {
    protocol_plans_with_body(id, &format!("{id} body"))
}

/// Plans for a `.agents/agents/<id>/agent.md` whose body is `body`.
pub(crate) fn protocol_plans_with_body(
    id: &str,
    body: &str,
) -> querymt_agent_runtime::config::DotagentsSubAgentPlans {
    use querymt_agent_core::dotagents::layer::{DotagentsLayer, DotagentsSource};
    use querymt_agent_runtime::config::DotagentsSubAgentPlan;
    // The plan `dotagents::plans_from_manifest` makes of a manifest with one
    // enabled internal delegation target and nothing else; built directly so
    // that the delegation fixtures do not name the dotagents package.
    let source = DotagentsSource::entry(
        DotagentsLayer::Workspace,
        format!(".agents/agents/{id}/agent.md"),
        id,
    );
    let plan = DotagentsSubAgentPlan {
        id: id.to_string(),
        info: super::AgentInfo {
            isolation: Default::default(),
            id: crate::roster::AgentId::try_from(id).expect("non-empty id"),
            name: id.to_string(),
            description: format!("{id} description"),
            capabilities: Vec::new(),
            required_capabilities: Vec::new(),
            meta: Some(serde_json::json!({
                "source": source.to_string(),
                "origin": "dotagents",
            })),
        },
        system_prompt: body.to_string(),
        model: None,
        tools: None,
        mcp_servers: Vec::new(),
        source,
        diagnostics: Vec::new(),
    };
    let mut plans = querymt_agent_runtime::config::DotagentsSubAgentPlans::default();
    plans.plans.insert(plan.id.clone(), plan);
    plans
}
