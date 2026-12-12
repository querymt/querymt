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
use std::path::PathBuf;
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

/// What every delegate of one runtime shares.
#[doc(hidden)]
#[derive(Clone)]
pub struct DelegateBuildParams {
    pub plugin_registry: Arc<PluginRegistry>,
    pub snapshot_policy: SnapshotPolicy,
    pub skills_project_root: PathBuf,
    pub workspace_service: Option<Arc<crate::worktree::WorkspaceService>>,
    pub repository_knowledge: Option<crate::agent::member_installers::SharedRepositoryKnowledge>,
    /// Counts the agents of the runtime that can use `repo_knowledge_query`
    /// and `repo_knowledge_get`; read by the "tools excluded" report.
    pub repository_retrieval_usable: Arc<std::sync::atomic::AtomicUsize>,
}

impl DelegateBuildParams {
    /// Parameters of a runtime with no snapshots, workspace or knowledge.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_tests(plugin_registry: Arc<PluginRegistry>) -> Self {
        Self {
            plugin_registry,
            snapshot_policy: SnapshotPolicy::None,
            skills_project_root: ".".into(),
            workspace_service: None,
            repository_knowledge: None,
            repository_retrieval_usable: Arc::default(),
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
    /// What every member is derived with, in order: the installers of the
    /// features of this package, then the composition root's (the mesh's,
    /// `composition`). The runtime provides the same list on its
    /// `MemberInstaller` port.
    installers: Vec<Arc<dyn crate::extension::MemberInstaller>>,
    /// The extensions and the mesh the composition root gives every member.
    /// Set when the runtime joins a mesh, so a member built later (on first
    /// use, or added at runtime) joins it too. Moves into the mesh package
    /// with task 7.9, which cuts `set_member_mesh`.
    composition: Arc<crate::agent::member_installers::CompositionMember>,
}

impl MemberContext {
    pub(crate) fn new(
        params: DelegateBuildParams,
        settings: DelegationSettings,
        storage: Arc<dyn StorageBackend>,
        event_fanout: Arc<EventFanout>,
    ) -> Self {
        let composition = Arc::new(crate::agent::member_installers::CompositionMember::default());
        let mut installers = crate::agent::member_installers::in_place_member_installers(&params);
        installers.push(composition.clone());
        Self {
            params,
            settings,
            storage,
            event_fanout,
            installers,
            composition,
        }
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

    /// The installers a member is derived with, in order.
    pub(crate) fn installers(&self) -> &[Arc<dyn crate::extension::MemberInstaller>] {
        &self.installers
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

/// Builds a local member the way a roster does, for tests outside this crate.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn build_member_for_tests(
    spec: &MemberBuildSpec,
    params: DelegateBuildParams,
    storage: Arc<dyn StorageBackend>,
) -> anyhow::Result<Arc<crate::agent::LocalAgentHandle>> {
    let ctx = MemberContext::new(
        params,
        DelegationSettings::default(),
        storage,
        Arc::new(EventFanout::new()),
    );
    build_local_member(spec, &ctx)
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
    crate::agent::derive_member::derive_member(spec, &base, ctx.installers())
}
