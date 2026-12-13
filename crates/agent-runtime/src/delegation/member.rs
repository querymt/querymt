//! Building member agents.
//!
//! The helpers that turn a tool list into specs and capabilities, the
//! context a roster builds its members with, and [`build_local_member`],
//! which derives a member through `derive_member`. The description of a
//! member ([`MemberBuildSpec`]) is configuration data and lives in
//! `config/member.rs`.

use super::roster::{AgentId, RosterError};
use crate::agent::core::SnapshotPolicy;
use crate::config::{
    DelegateConfig, DelegationSettings, RemoteAgentConfig, ToolSpec, ToolSpecError,
};
use crate::session::backend::StorageBackend;
use crate::worktree::DelegationIsolation;
use querymt::plugin::host::PluginRegistry;
use querymt_agent_services::event_fanout::EventFanout;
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
        Ok(())
    }
}

/// Parses tool selectors; keeps the valid ones and the first error.
pub fn parse_tool_specs<I, S>(tools: I) -> (Vec<ToolSpec>, Option<ToolSpecError>)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut specs = Vec::new();
    let mut error = None;
    for tool in tools {
        match tool.as_ref().parse() {
            Ok(spec) => specs.push(spec),
            Err(e) => {
                error.get_or_insert(e);
            }
        }
    }
    (specs, error)
}

pub use crate::config::{
    MemberBuildSpec, RuntimeScope, available_local_tool_names, infer_required_capabilities,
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
            .find(|name| crate::tools::builtins::REPOSITORY_TOOL_NAMES.contains(name))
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
    pub workspace_service: Option<Arc<crate::worktree::WorkspaceService>>,
    pub repository_knowledge: Option<crate::agent::member_installers::SharedRepositoryKnowledge>,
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
    parent: std::sync::OnceLock<std::sync::Weak<crate::agent::LocalAgentHandle>>,
    /// The extensions and the mesh the composition root gives every member.
    /// Set when the runtime joins a mesh, so a member built later (on first
    /// use, or added at runtime) joins it too. The runtime registers it on
    /// its port after the installers of the features. Moves into the mesh
    /// package with task 7.9, which cuts `set_member_mesh`.
    composition: Arc<crate::agent::member_installers::CompositionMember>,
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
            composition: Arc::default(),
        }
    }

    /// Binds the roster to the runtime whose port its members are derived
    /// with. The first binding stays.
    pub(crate) fn bind_parent(&self, parent: &Arc<crate::agent::LocalAgentHandle>) {
        let _ = self.parent.set(Arc::downgrade(parent));
    }

    fn parent(&self) -> Option<Arc<crate::agent::LocalAgentHandle>> {
        self.parent.get().and_then(std::sync::Weak::upgrade)
    }

    /// The mesh's part of a member, which the runtime registers on its port.
    pub(crate) fn composition(&self) -> Arc<crate::agent::member_installers::CompositionMember> {
        self.composition.clone()
    }

    /// Composes every member built from now on with the extensions `make`
    /// lists.
    pub(crate) fn with_member_extensions(
        self,
        make: Option<crate::extension::MemberExtensions>,
    ) -> Self {
        self.composition.set_extensions(make);
        self
    }

    pub fn set_member_mesh(&self, mesh: Option<Arc<dyn crate::extension::MemberMesh>>) {
        self.composition.set_mesh(mesh);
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
/// `params` holds (workspace service, repository knowledge), and `skills_root`
/// is where it discovers skills. The roster holds no member.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn parent_for_tests(
    params: DelegateBuildParams,
    skills_root: std::path::PathBuf,
    storage: Arc<dyn StorageBackend>,
) -> Arc<crate::agent::LocalAgentHandle> {
    use super::roster::{AgentRoster, RosterSnapshot};
    use crate::agent::agent_config_builder::AgentConfigBuilder;
    let plugin_registry = params.plugin_registry.clone();
    let knowledge = params.repository_knowledge.clone();
    let workspace_service = params.workspace_service.clone();
    let ctx = MemberContext::new(
        params,
        DelegationSettings::default(),
        storage.clone(),
        Arc::new(EventFanout::new()),
    );
    let roster = Arc::new(AgentRoster::new(ctx, RosterSnapshot::default(), true));
    let mut builder = AgentConfigBuilder::new(
        plugin_registry,
        storage,
        querymt::LLMParams::new()
            .provider("mock")
            .model("mock-model"),
    )
    .with_project_root(skills_root)
    .with_repository_knowledge(knowledge);
    if let Some(service) = workspace_service {
        builder = builder.with_workspace_service(service);
    }
    let handle = Arc::new(crate::agent::LocalAgentHandle::from_config_with(
        Arc::new(builder.build()),
        vec![crate::delegation::members::members_factory(roster.clone())],
    ));
    handle.config.bind_owner_host(&handle);
    roster.context().bind_parent(&handle);
    handle
}

/// Builds a local member the way a roster does, for tests outside this crate;
/// `skills_root` is the folder its parent discovers skills in.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn build_member_for_tests(
    spec: &MemberBuildSpec,
    params: DelegateBuildParams,
    skills_root: std::path::PathBuf,
    storage: Arc<dyn StorageBackend>,
) -> anyhow::Result<Arc<crate::agent::LocalAgentHandle>> {
    let parent = parent_for_tests(params, skills_root, storage);
    let roster = crate::delegation::members::roster_of(&parent).expect("the parent has a roster");
    build_local_member(spec, roster.context())
}

/// Builds one local member on the context's event stream. This is the only
/// function that builds a member.
pub(crate) fn build_local_member(
    spec: &MemberBuildSpec,
    ctx: &MemberContext,
) -> anyhow::Result<Arc<crate::agent::LocalAgentHandle>> {
    check_member_against(spec, ctx)?;
    let base = crate::agent::derive_member::MemberBase {
        plugin_registry: ctx.params.plugin_registry.clone(),
        storage: ctx.storage.clone(),
        event_fanout: ctx.event_fanout.clone(),
        snapshot_policy: ctx.params.snapshot_policy,
    };
    // The installers are the parent's port: what its extensions registered.
    let Some(parent) = ctx.parent() else {
        #[cfg(any(test, feature = "test-support"))]
        {
            // A roster that belongs to no runtime (the standalone rosters of
            // tests): members get the skills and the mesh's part only.
            let installers =
                crate::agent::member_installers::standalone_installers(ctx.composition());
            return crate::agent::derive_member::derive_member(spec, &base, &installers);
        }
        #[cfg(not(any(test, feature = "test-support")))]
        anyhow::bail!("the runtime of this roster is gone");
    };
    crate::agent::derive_member::derive_member(spec, &base, parent.ports().member_installers())
}
