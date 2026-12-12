//! Deriving a member runtime from its parent (design D3).

use crate::agent::LocalAgentHandle;
use crate::agent::agent_config_builder::AgentConfigBuilder;
use crate::agent::core::SnapshotPolicy;
use crate::config::{MemberBuildSpec, RuntimeScope};
use crate::extension::{InstallError, MemberBuilder, MemberInstaller};
use crate::session::backend::StorageBackend;
use querymt::plugin::host::PluginRegistry;
use querymt_agent_services::event_fanout::EventFanout;
use querymt_agent_services::snapshot::GitSnapshotBackend;
use std::sync::Arc;

/// What a member takes from its parent runtime itself, whatever extensions
/// are composed: the plugin registry, the storage, the event stream and the
/// snapshot policy (the kernel's own settings).
#[derive(Clone)]
pub struct MemberBase {
    /// The plugins the member's providers come from.
    pub plugin_registry: Arc<PluginRegistry>,
    /// The parent's storage.
    pub storage: Arc<dyn StorageBackend>,
    /// The parent's event stream: a member is observed on it.
    pub event_fanout: Arc<EventFanout>,
    /// The parent's snapshot policy; the backend follows it.
    pub snapshot_policy: SnapshotPolicy,
}

/// Builds a member runtime from `spec`: the kernel's settings (model, tool
/// policy, MCP servers and, for a member that inherits its runtime's
/// settings, snapshot policy and backend, mode, permissions) and then what
/// each of `installers` contributes, in list order.
///
/// # Errors
///
/// The member has no model configured, or an installer failed.
pub fn derive_member(
    spec: &MemberBuildSpec,
    base: &MemberBase,
    installers: &[Arc<dyn MemberInstaller>],
) -> anyhow::Result<Arc<LocalAgentHandle>> {
    let tools = &spec.tools;
    let mut b = AgentConfigBuilder::new(
        base.plugin_registry.clone(),
        base.storage.clone(),
        spec.llm_params()?,
    )
    .with_agent_id(spec.id.to_string())
    .with_template_vars(spec.template_vars.clone())
    .with_event_fanout(base.event_fanout.clone());

    // Infer the policy like the single-agent path: any external tool spec,
    // resolved MCP selection or attached MCP server needs BuiltInAndProvider
    // so MCP tools and skills reach the LLM, even when the tool list is
    // empty; otherwise BuiltInOnly is sufficient.
    let policy = spec.tool_policy.unwrap_or_else(|| {
        crate::agent::tools::infer_restricted_tool_policy(tools, &spec.mcp_servers)
    });
    b = b.with_tool_policy(policy);
    if !tools.is_empty() {
        b = b.with_allowed_tools(tools.clone());
    }

    // Attach resolved MCP servers through the existing lifecycle.
    if !spec.mcp_servers.is_empty() {
        b = b.with_mcp_servers(spec.mcp_servers.clone());
    }

    if spec.scope == RuntimeScope::Inherit {
        b = b.with_snapshot_policy(base.snapshot_policy);
        if base.snapshot_policy != SnapshotPolicy::None {
            b = b.with_snapshot_backend(Arc::new(GitSnapshotBackend::new()));
        }
        b = b
            .with_agent_mode(spec.mode)
            .with_snapshot_from_execution(&spec.execution)
            .with_permissions(spec.permissions.clone());
    }

    let mut member = MemberBuilder::new(b);
    for installer in installers {
        installer
            .install_member(spec, &mut member)
            .map_err(member_install_error)?;
    }
    let parts = member.finish();

    let handle = Arc::new(LocalAgentHandle::from_config_with(
        Arc::new(parts.config.build()),
        parts.extensions,
    ));
    handle.config.bind_owner_host(&handle);
    for step in parts.after_build {
        step(&handle);
    }
    Ok(handle)
}

/// The error a member's build fails with when an installer fails: what the
/// installer reported, as when its part was written by `build_local_member`
/// itself (the message of `querymt/agents/add` and of the root's build is
/// unchanged); the other install errors as they are.
fn member_install_error(error: InstallError) -> anyhow::Error {
    match error {
        InstallError::Failed { source, .. } => anyhow::anyhow!(source),
        error => error.into(),
    }
}
