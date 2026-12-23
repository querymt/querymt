//! Building member agents.
//!
//! The helpers that turn a tool list into specs and capabilities, the
//! context a roster builds its members with, and [`build_local_member`],
//! which derives a member through `derive_member`. The description of a
//! member ([`MemberBuildSpec`]) is configuration data and lives in
//! `config/member.rs`.

use super::roster::{AgentId, RosterError};
use querymt::plugin::host::PluginRegistry;
use querymt_agent_config::config::{
    DelegateConfig, DelegationSettings, RemoteAgentConfig, ToolSpec,
};
use querymt_agent_core::config::execution::SnapshotPolicy;
use querymt_agent_kernel::session::backend::StorageBackend;
use querymt_agent_services::event_fanout::EventFanout;
use querymt_agent_services::worktree::DelegationIsolation;
use std::sync::Arc;

/// The description of a member, used by TOML, Rust and ACP alike.
///
/// Input from outside the process (`querymt/agents/add`) is checked by
/// [`MemberSpec::check_external`] before it is lowered.
#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum MemberSpec {
    Local(Box<DelegateConfig>),
    Remote(RemoteAgentConfig),
}

impl MemberSpec {
    /// The member's ID as written, before it is validated.
    pub fn raw_id(&self) -> &str {
        match self {
            Self::Local(delegate) => &delegate.id,
            Self::Remote(remote) => &remote.id,
        }
    }

    /// Rejects what a client must not be able to ask a runtime to do.
    ///
    /// - A system prompt part that names a file: the runtime would read it
    ///   on the client's behalf, and `resolved()` would otherwise drop it
    ///   without a word.
    /// - `vars`, literal values included: only the loaded configuration
    ///   declares template variables, so a client can neither make the
    ///   runtime read a file, an environment variable or a command's output
    ///   on its behalf nor declare a var of its own.
    /// - `hooks`: they run commands on the host, so only a configuration the
    ///   user chose may declare them. Hooks that are off or empty are no
    ///   hooks and are accepted.
    ///
    /// `${VAR}` in `api_key` is not expanded for such input, so a client
    /// cannot send an environment secret to an endpoint it chose.
    pub fn check_external(&self, id: &AgentId) -> Result<(), RosterError> {
        if let Self::Local(delegate) = self
            && delegate.system.iter().any(|part| part.resolved().is_none())
        {
            return Err(RosterError::FilePromptPart { id: id.clone() });
        }
        if let Self::Local(delegate) = self
            && !delegate.vars.is_empty()
        {
            return Err(RosterError::VarsNotAccepted { id: id.clone() });
        }
        if let Self::Local(delegate) = self
            && delegate.hooks.is_active()
        {
            return Err(RosterError::HooksUnsupported);
        }
        Ok(())
    }
}
pub use querymt_agent_config::config::{
    MemberBuildSpec, RuntimeScope, available_local_tool_names, infer_required_capabilities,
    parse_tool_specs,
};

/// Checks what building a member needs from the runtime it joins.
pub(crate) fn check_member_against(
    spec: &MemberBuildSpec,
    ctx: &MemberContext,
) -> Result<(), RosterError> {
    if spec.isolation == DelegationIsolation::Isolated && ctx.params.workspace_service.is_none() {
        return Err(RosterError::IsolationWithoutWorkspace {
            id: spec.id.clone(),
        });
    }
    if spec.scope == RuntimeScope::Inherit
        && ctx.params.repository_knowledge.is_none()
        && let Some(tool) = spec
            .tools
            .iter()
            .filter_map(ToolSpec::as_builtin)
            .find(|name| {
                querymt_agent_services::tools::builtins::REPOSITORY_TOOL_NAMES.contains(name)
            })
    {
        return Err(RosterError::RepositoryKnowledgeDisabled {
            id: spec.id.clone(),
            tool: tool.to_string(),
        });
    }
    Ok(())
}

/// What every delegate of one runtime shares: the plugins and snapshot
/// policy its members are built with, and the two facts that `check_member_against`
/// holds a member's description against. What the features give a member
/// (skills, middleware, worktree, knowledge delivery) is not here: each
/// extension registers its installer on the runtime's port.
#[doc(hidden)]
#[derive(Clone)]
pub struct DelegateBuildParams {
    pub plugin_registry: Arc<PluginRegistry>,
    pub snapshot_policy: SnapshotPolicy,
    pub workspace_service: Option<Arc<querymt_agent_services::worktree::WorkspaceService>>,
    pub repository_knowledge:
        Option<querymt_agent_kernel::agent::member_installers::SharedRepositoryKnowledge>,
}

impl DelegateBuildParams {
    /// Parameters of a runtime with no snapshots, workspace or knowledge.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_tests(plugin_registry: Arc<PluginRegistry>) -> Self {
        Self {
            plugin_registry,
            snapshot_policy: SnapshotPolicy::None,
            workspace_service: None,
            repository_knowledge: None,
        }
    }
}

/// What every member of one runtime shares: the settings above, the
/// delegation settings, the storage, the event stream and the mesh. Owned by
/// the roster, so a member cannot be built on a different event stream.
pub struct MemberContext {
    pub params: DelegateBuildParams,
    pub settings: DelegationSettings,
    pub storage: Arc<dyn StorageBackend>,
    pub event_fanout: Arc<EventFanout>,
    /// The runtime this roster belongs to, set once its handle is installed
    /// (`build_root`). A member is derived with what that runtime's
    /// `MemberInstaller` port lists.
    parent: std::sync::OnceLock<std::sync::Weak<querymt_agent_kernel::agent::AgentRuntime>>,
}

impl MemberContext {
    pub(crate) fn new(
        params: DelegateBuildParams,
        settings: DelegationSettings,
        storage: Arc<dyn StorageBackend>,
        event_fanout: Arc<EventFanout>,
    ) -> Self {
        Self {
            params,
            settings,
            storage,
            event_fanout,
            parent: std::sync::OnceLock::new(),
        }
    }

    /// Binds the roster to the runtime whose port its members are derived
    /// with. The first binding stays.
    pub(crate) fn bind_parent(&self, parent: &Arc<querymt_agent_kernel::agent::AgentRuntime>) {
        let _ = self.parent.set(Arc::downgrade(parent));
    }

    fn parent(&self) -> Option<Arc<querymt_agent_kernel::agent::AgentRuntime>> {
        self.parent.get().and_then(std::sync::Weak::upgrade)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn for_tests(
        plugin_registry: Arc<PluginRegistry>,
        storage: Arc<dyn StorageBackend>,
    ) -> Self {
        Self::new(
            DelegateBuildParams::for_tests(plugin_registry),
            DelegationSettings::default(),
            storage,
            Arc::new(EventFanout::new()),
        )
    }
}

/// A runtime for tests whose roster derives its members with the installers
/// that runtime's extensions register: its configuration carries what
/// `params` holds (repository knowledge; a workspace service reaches it
/// through the worktree extension the caller lists in `extensions`), and `skills_root`
/// is where it discovers skills. The roster holds no member.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn parent_for_tests(
    params: DelegateBuildParams,
    skills_root: std::path::PathBuf,
    storage: Arc<dyn StorageBackend>,
    middleware_member: querymt_agent_kernel::extension::ExtensionFactory,
    extensions: Vec<querymt_agent_kernel::extension::ExtensionFactory>,
) -> Arc<querymt_agent_kernel::agent::AgentRuntime> {
    use super::roster::{AgentRoster, RosterSnapshot};
    use querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder;
    let plugin_registry = params.plugin_registry.clone();
    let knowledge = params.repository_knowledge.clone();
    let ctx = MemberContext::new(
        params,
        DelegationSettings::default(),
        storage.clone(),
        Arc::new(EventFanout::new()),
    );
    let roster = Arc::new(AgentRoster::new(ctx, RosterSnapshot::default(), true));
    let builder = AgentConfigBuilder::new(
        plugin_registry,
        storage,
        querymt::LLMParams::new()
            .provider("mock")
            .model("mock-model"),
    )
    .with_project_root(skills_root)
    .with_repository_knowledge(knowledge);
    // The composition root lists the middleware's member installer, built
    // from the table of the built-in middleware (task 8.8); the caller
    // passes it (`querymt_agent_middleware::member_factory(table)`).
    let mut factories = vec![
        crate::members::members_factory(roster.clone()),
        middleware_member,
    ];
    factories.extend(extensions);
    let handle = Arc::new(querymt_agent_kernel::agent::AgentRuntime::from_config_with(
        Arc::new(builder.build()),
        factories,
    ));
    roster.context().bind_parent(&handle);
    handle
}

/// Builds a local member the way a roster does, for tests outside this crate;
/// `skills_root` is the folder its parent discovers skills in, and
/// `extensions` are what the composition root lists besides the roster's (the
/// skills package's `member_factory`, which this package does not depend on);
/// `middleware_member` is the middleware package's member installer over its
/// table (DEV-160: delegation does not depend on that package either).
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn build_member_for_tests(
    spec: &MemberBuildSpec,
    params: DelegateBuildParams,
    skills_root: std::path::PathBuf,
    storage: Arc<dyn StorageBackend>,
    middleware_member: querymt_agent_kernel::extension::ExtensionFactory,
    extensions: Vec<querymt_agent_kernel::extension::ExtensionFactory>,
) -> anyhow::Result<Arc<querymt_agent_kernel::agent::AgentRuntime>> {
    let parent = parent_for_tests(params, skills_root, storage, middleware_member, extensions);
    let roster = crate::members::roster_of(&parent).expect("the parent has a roster");
    build_local_member(spec, roster.context())
}

fn member_base(ctx: &MemberContext) -> querymt_agent_kernel::agent::derive_member::MemberBase {
    querymt_agent_kernel::agent::derive_member::MemberBase {
        plugin_registry: ctx.params.plugin_registry.clone(),
        storage: ctx.storage.clone(),
        event_fanout: ctx.event_fanout.clone(),
        snapshot_policy: ctx.params.snapshot_policy,
    }
}

/// Builds one local member on the context's event stream. This is the only
/// function that builds a member.
pub(crate) fn build_local_member(
    spec: &MemberBuildSpec,
    ctx: &MemberContext,
) -> anyhow::Result<Arc<querymt_agent_kernel::agent::AgentRuntime>> {
    check_member_against(spec, ctx)?;
    let base = member_base(ctx);
    // The installers are the parent's port: what its extensions registered.
    let Some(parent) = ctx.parent() else {
        #[cfg(any(test, feature = "test-support"))]
        {
            // A roster that belongs to no runtime (the standalone rosters of
            // tests): members get no feature's installer.
            return querymt_agent_kernel::agent::derive_member::derive_member(spec, &base, &[]);
        }
        #[cfg(not(any(test, feature = "test-support")))]
        anyhow::bail!("the runtime of this roster is gone");
    };
    querymt_agent_kernel::agent::derive_member::derive_member(
        spec,
        &base,
        parent.ports().member_installers(),
    )
}

/// Builds a member of a roster that belongs to no runtime, on the given
/// storage and event stream, with the given installers: for tests outside
/// this crate that need a feature's part of a member (the skills package's
/// installer, which this package does not depend on).
///
/// # Errors
///
/// Fails when the member does not match its description or does not build.
#[cfg(any(test, feature = "test-support"))]
pub fn build_member_with_installers_for_tests(
    spec: &MemberBuildSpec,
    params: DelegateBuildParams,
    storage: Arc<dyn StorageBackend>,
    event_fanout: Arc<EventFanout>,
    installers: &[Arc<dyn querymt_agent_kernel::extension::MemberInstaller>],
) -> anyhow::Result<Arc<querymt_agent_kernel::agent::AgentRuntime>> {
    let ctx = MemberContext::new(params, DelegationSettings::default(), storage, event_fanout);
    check_member_against(spec, &ctx)?;
    querymt_agent_kernel::agent::derive_member::derive_member(spec, &member_base(&ctx), installers)
}
