//! The delegation fixtures of the tests of this directory that name ACP items
//! (task 9.2, deviations.md DEV-185): `middleware_parts()` and the wrappers
//! `plain_root()` and `root_with_member_and_plans()` over it, bound the way
//! `querymt-agent-delegation` binds them to its own `real_middleware()`. The logic has
//! one definition, in `querymt_agent_delegation::root_fixtures`.

use querymt_agent_delegation::root_fixtures::{
    MiddlewareParts, Seen, plain_root_over, root_with_member_and_plans_over,
};
use querymt_agent_runtime::agent::AgentRuntime;
use std::sync::Arc;

/// The built-in middleware's table and member installer for the roots of these
/// fixtures (the package is `querymt-agent`'s dependency, delegation's fixtures take
/// both as a parameter, DEV-160).
pub(crate) fn middleware_parts() -> MiddlewareParts {
    let table = Arc::new(querymt_agent_middleware::middleware_table());
    MiddlewareParts {
        member_installer: querymt_agent_middleware::member_factory(table.clone()),
        table,
    }
}

pub(crate) async fn plain_root() -> (Arc<AgentRuntime>, tempfile::TempDir, Seen) {
    plain_root_over(middleware_parts()).await
}

/// A root with one member `helper`, whose `tools` selection is `tools`.
pub(crate) async fn root_with_member_and_plans(
    tools: &[&str],
    protocol_plans: Option<querymt_agent_runtime::config::DotagentsSubAgentPlans>,
) -> (Arc<AgentRuntime>, tempfile::TempDir) {
    root_with_member_and_plans_over(tools, protocol_plans, middleware_parts()).await
}
