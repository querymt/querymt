//! The extension methods of the runtime, registered with the method router
//! (design D4), from in-place extension values.
//!
//! Each method is a [`Method`] type with its handler in a function of its own,
//! so that only that handler's state is on the stack while its future is
//! created (the property `ext_method_handler` documented). The handlers call
//! the `handle_ext_*` functions of the sibling files, which parse their own
//! parameters, so every method keeps the invalid-params answer it has today
//! (deviations.md DEV-11): the router parses into [`RawParams`], which keeps
//! the text and reads the session id the transport needs.
//!
//! The `when` predicates reproduce the conditions of
//! `control/capabilities.rs` `get_capabilities`, which now lists what the
//! router lists.

use super::*;
use crate::extension::{
    AgentRuntimeBuilder, CallCx, Extension, ExtensionId, HostedSession, InstallError,
    InstalledExtensions, Method, RawParams, RawReply, RuntimeState, SessionHost,
};

/// The state of the extensions that own some: the extension values, shared
/// with the handle (see `LocalAgentHandle::feature_state`).
pub(crate) struct FeatureState {
    pub(crate) auth: Arc<super::ext_auth::Auth>,
    pub(crate) models: Arc<super::ext_models::Models>,
    pub(crate) recipes: Arc<super::ext_recipes::Recipes>,
    /// What extensions that the composition root adds keep in the runtime
    /// (the mesh's state, its shutdown hook).
    pub(crate) state: Arc<RuntimeState>,
}

impl FeatureState {
    pub(crate) fn new(
        model_inventory: crate::model_inventory::ModelInventory,
        oauth_service: crate::auth::service::OAuthService,
    ) -> Self {
        Self {
            auth: Arc::new(super::ext_auth::Auth::new(oauth_service)),
            models: Arc::new(super::ext_models::Models::new(model_inventory)),
            recipes: Arc::new(super::ext_recipes::Recipes::new()),
            state: Arc::default(),
        }
    }

    /// The runtime shut down: its extensions release what they hold.
    pub(crate) fn runtime_shutdown(&self, handle: &LocalAgentHandle) {
        self.state.run_shutdown(handle);
    }
}

/// A [`Method`] type and the function that serves it.
macro_rules! served {
    ($ext:ty, $method:ident, $name:expr, $serve:ident, |$h:ident, $req:ident| $call:expr) => {
        pub(crate) struct $method;

        impl Method for $method {
            const NAME: &'static str = $name;
            type Params = RawParams;
            type Reply = RawReply;
        }

        async fn $serve(_: &$ext, cx: CallCx<'_>, params: RawParams) -> Result<RawReply, Error> {
            let $h = cx.runtime();
            #[allow(unused_variables)]
            let $req = params.into_request($name);
            $call.await.map(RawReply::from)
        }
    };
}

pub(super) fn always(_: &LocalAgentHandle) -> bool {
    true
}

pub(super) fn with_profiles(h: &LocalAgentHandle) -> bool {
    h.profiles().is_some()
}

pub(super) fn with_profiles_or_mesh(h: &LocalAgentHandle) -> bool {
    h.profiles().is_some() || mesh_running(h)
}

/// Whether a mesh is running: an `EndpointResolver` is present and active
/// (design D4).
fn mesh_running(h: &LocalAgentHandle) -> bool {
    h.ports()
        .endpoint_resolver()
        .is_some_and(|endpoints| endpoints.mesh_active())
}

pub(super) fn with_workspace_service(h: &LocalAgentHandle) -> bool {
    h.config.workspace_service().is_some()
}

pub(super) fn with_session_lifecycle(h: &LocalAgentHandle) -> bool {
    h.supports_session_lifecycle_contract()
}

pub(super) fn with_session_pins(h: &LocalAgentHandle) -> bool {
    h.config.provider.history_store().supports_session_pins()
}

pub(super) fn with_session_naming(h: &LocalAgentHandle) -> bool {
    h.config.provider.history_store().supports_session_naming()
}

macro_rules! extension_value {
    ($ty:ident, $id:literal) => {
        pub(crate) struct $ty;

        impl $ty {
            const ID: ExtensionId = ExtensionId::new($id);
        }
    };
}

/// An extension notification type. The payload is open: senders still go
/// through `notify_all_clients`, and registering the type is what lists it.
macro_rules! announced {
    ($ty:ident, $name:expr) => {
        pub(crate) struct $ty;

        impl crate::extension::Notification for $ty {
            const NAME: &'static str = $name;
            type Payload = serde_json::Value;
        }
    };
}

announced!(InputState, crate::acp::shared::QMT_NOTIFICATION_INPUT_STATE);
announced!(
    RuntimeChanged,
    crate::acp::shared::QMT_NOTIFICATION_RUNTIME_CHANGED
);
announced!(
    SessionPlansChanged,
    crate::acp::shared::QMT_NOTIFICATION_SESSION_PLANS_CHANGED
);
announced!(
    McpAuthRequired,
    crate::acp::shared::QMT_NOTIFICATION_MCP_AUTH_REQUIRED
);
announced!(
    ToolsChanged,
    crate::acp::shared::QMT_NOTIFICATION_TOOLS_CHANGED
);
announced!(
    SessionPinsChanged,
    crate::acp::shared::QMT_NOTIFICATION_SESSION_PINS_CHANGED
);
announced!(
    ModelsChanged,
    crate::acp::shared::QMT_NOTIFICATION_MODELS_CHANGED
);
announced!(
    AgentsChanged,
    crate::acp::shared::QMT_NOTIFICATION_AGENTS_CHANGED
);
announced!(
    DelegationUpdate,
    crate::acp::shared::QMT_NOTIFICATION_DELEGATION_UPDATE
);
announced!(
    DelegateModelsChanged,
    crate::acp::shared::QMT_NOTIFICATION_DELEGATE_MODELS_CHANGED
);

// ── core ──────────────────────────────────────────────────────────────────

extension_value!(Core, "core");

served!(
    Core,
    Capabilities,
    "querymt/capabilities",
    serve_capabilities,
    |h, req| h.handle_ext_capabilities()
);

impl Extension for Core {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.method::<Capabilities, _, _>(&self, serve_capabilities)
            .when(always);
        Ok(())
    }
}

// ── sessions ──────────────────────────────────────────────────────────────

extension_value!(Sessions, "sessions");

served!(
    Sessions,
    SessionSteer,
    "querymt/session/steer",
    serve_session_steer,
    |h, req| h.handle_ext_session_submit_input(req, crate::agent::messages::InputDelivery::Steer)
);
served!(
    Sessions,
    SessionQueue,
    "querymt/session/queue",
    serve_session_queue,
    |h, req| h.handle_ext_session_submit_input(req, crate::agent::messages::InputDelivery::Queue)
);
served!(
    Sessions,
    SessionDiscardQueuedInput,
    "querymt/session/discardQueuedInput",
    serve_session_discard_queued_input,
    |h, req| h.handle_ext_session_discard_queued_input(req)
);
served!(
    Sessions,
    SessionRuntimeState,
    "querymt/session/runtimeState",
    serve_session_runtime_state,
    |h, req| h.handle_ext_session_runtime_state(req)
);
served!(
    Sessions,
    SessionTools,
    "querymt/session/tools",
    serve_session_tools,
    |h, req| h.handle_ext_session_tools(req)
);
served!(
    Sessions,
    SessionHistory,
    "querymt/session/history",
    serve_session_history,
    |h, req| h.handle_ext_session_history(req)
);
served!(
    Sessions,
    SessionLookup,
    querymt_agent_protocol_types::session::reference::LOOKUP_METHOD,
    serve_session_lookup,
    |h, req| h.handle_ext_session_lookup(req)
);
served!(
    Sessions,
    SessionToolContent,
    "querymt/session/toolContent",
    serve_session_tool_content,
    |h, req| h.handle_ext_session_tool_content(req)
);
served!(
    Sessions,
    SessionUndo,
    "querymt/session/undo",
    serve_session_undo,
    |h, req| h.handle_ext_session_undo(req)
);
served!(
    Sessions,
    SessionRedo,
    "querymt/session/redo",
    serve_session_redo,
    |h, req| h.handle_ext_session_redo(req)
);
served!(
    Sessions,
    SessionUndoStack,
    "querymt/session/undoStack",
    serve_session_undo_stack,
    |h, req| h.handle_ext_session_undo_stack(req)
);
served!(
    Sessions,
    SessionGetLifecycle,
    "querymt/session/getLifecycle",
    serve_session_get_lifecycle,
    |h, req| h.handle_ext_session_get_lifecycle(req)
);
served!(
    Sessions,
    SessionSetLifecycle,
    "querymt/session/setLifecycle",
    serve_session_set_lifecycle,
    |h, req| h.handle_ext_session_set_lifecycle(req)
);
served!(
    Sessions,
    SessionSetPinned,
    "querymt/session/setPinned",
    serve_session_set_pinned,
    |h, req| h.handle_ext_session_set_pinned(req)
);
served!(
    Sessions,
    SessionSetTitle,
    "querymt/session/setTitle",
    serve_session_set_title,
    |h, req| h.handle_ext_session_set_title(req)
);

impl Extension for Sessions {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        // Session-scoped (design D4, task 3.1): the scope is for the
        // transport. Like every call, these are served by the connection's
        // runtime; each handler finds the owner of the session itself
        // (`execute_session_operation`, `owned_session_ref`,
        // `running_session_ref`, `observe_session_runtimes`).
        b.method::<SessionSteer, _, _>(&self, serve_session_steer)
            .when(always)
            .session_scoped(|p| p.session_id())
            .attach_first();
        b.method::<SessionQueue, _, _>(&self, serve_session_queue)
            .when(always)
            .session_scoped(|p| p.session_id())
            .attach_first();
        b.method::<SessionDiscardQueuedInput, _, _>(&self, serve_session_discard_queued_input)
            .when(always)
            .session_scoped(|p| p.session_id())
            .attach_first();
        b.method::<SessionRuntimeState, _, _>(&self, serve_session_runtime_state)
            .when(always)
            .session_scoped(|p| p.session_id());
        b.method::<SessionTools, _, _>(&self, serve_session_tools)
            .when(always)
            .session_scoped(|p| p.session_id());
        b.method::<SessionHistory, _, _>(&self, serve_session_history)
            .when(always);
        b.method::<SessionLookup, _, _>(&self, serve_session_lookup)
            .when(always);
        b.method::<SessionToolContent, _, _>(&self, serve_session_tool_content)
            .when(always);
        b.method::<SessionUndo, _, _>(&self, serve_session_undo)
            .when(always);
        b.method::<SessionRedo, _, _>(&self, serve_session_redo)
            .when(always);
        b.method::<SessionUndoStack, _, _>(&self, serve_session_undo_stack)
            .when(always);
        b.method::<SessionGetLifecycle, _, _>(&self, serve_session_get_lifecycle)
            .when(with_session_lifecycle);
        b.method::<SessionSetLifecycle, _, _>(&self, serve_session_set_lifecycle)
            .when(with_session_lifecycle);
        b.method::<SessionSetPinned, _, _>(&self, serve_session_set_pinned)
            .when(with_session_pins);
        b.method::<SessionSetTitle, _, _>(&self, serve_session_set_title)
            .when(with_session_naming);
        let _ = b.notification::<InputState>();
        let _ = b.notification::<RuntimeChanged>();
        let _ = b.notification::<SessionPlansChanged>();
        let _ = b.notification::<McpAuthRequired>();
        let _ = b.notification::<ToolsChanged>();
        let _ = b.notification_when::<SessionPinsChanged>(with_session_pins);
        b.report(|parts, rt| {
            let features = &mut parts.features;
            features.session_lifecycle = rt.supports_session_lifecycle_contract();
            features.session_pins = with_session_pins(rt);
            features.session_source_listing = true;
            features.session_history_window = true;
            features.session_tool_content = true;
            features.session_mcp_replace = true;
            features.steering = true;
        });
        Ok(())
    }
}

// ── worktree ──────────────────────────────────────────────────────────────

/// The worktree extension, in place until task 8.1 moves it. It states
/// at install that a runtime with a workspace service cannot resume a
/// stored session from cold for a turn that does not act for the owner
/// (task 7.6, design D6). It does not state owner rules: a workspace
/// service does not refuse a restricted prompt turn.
pub(crate) struct Worktree {
    managed: bool,
    /// What a member of this runtime gets of it (task 7.8): the shared
    /// workspace service. Only a runtime with a roster derives members.
    member_installer: Option<Arc<dyn crate::extension::MemberInstaller>>,
}

impl Worktree {
    const ID: ExtensionId = ExtensionId::new("worktree");

    pub(crate) fn of(config: &crate::agent::agent_config::AgentConfig) -> Self {
        Self {
            managed: config.workspace_service().is_some(),
            member_installer: crate::agent::member_installers::worktree_installer(config),
        }
    }
}

served!(
    Worktree,
    WorktreeCreate,
    "querymt/worktree/create",
    serve_worktree_create,
    |h, req| h.handle_ext_worktree_create(req)
);
served!(
    Worktree,
    WorktreeHandoff,
    "querymt/worktree/handoff",
    serve_worktree_handoff,
    |h, req| h.handle_ext_worktree_handoff(req)
);
served!(
    Worktree,
    WorktreeList,
    "querymt/worktree/list",
    serve_worktree_list,
    |h, req| h.handle_ext_worktree_list()
);
served!(
    Worktree,
    WorktreeStatus,
    "querymt/worktree/status",
    serve_worktree_status,
    |h, req| h.handle_ext_worktree_status(req)
);
served!(
    Worktree,
    WorktreeResult,
    "querymt/worktree/result",
    serve_worktree_result,
    |h, req| h.handle_ext_worktree_result(req)
);
served!(
    Worktree,
    WorktreePublish,
    "querymt/worktree/publish",
    serve_worktree_publish,
    |h, req| h.handle_ext_worktree_publish(req)
);
served!(
    Worktree,
    WorktreeMerge,
    "querymt/worktree/merge",
    serve_worktree_merge,
    |h, req| h.handle_ext_worktree_merge(req)
);
served!(
    Worktree,
    WorktreeRemove,
    "querymt/worktree/remove",
    serve_worktree_remove,
    |h, req| h.handle_ext_worktree_remove(req)
);
served!(
    Worktree,
    WorktreeRecover,
    "querymt/worktree/recover",
    serve_worktree_recover,
    |h, req| h.handle_ext_worktree_recover(req)
);
served!(
    Worktree,
    WorktreeArchive,
    "querymt/worktree/archive",
    serve_worktree_archive,
    |h, req| h.handle_ext_worktree_archive(req)
);

impl Extension for Worktree {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        if self.managed {
            b.restricted_cold_resume(|| false);
        }
        if let Some(installer) = &self.member_installer {
            b.ports().member_installer(installer.clone());
        }
        // The ten worktree methods are listed while the runtime manages
        // worktrees (it has a workspace service).
        b.method::<WorktreeCreate, _, _>(&self, serve_worktree_create)
            .when(with_workspace_service);
        b.method::<WorktreeHandoff, _, _>(&self, serve_worktree_handoff)
            .when(with_workspace_service);
        b.method::<WorktreeList, _, _>(&self, serve_worktree_list)
            .when(with_workspace_service);
        b.method::<WorktreeStatus, _, _>(&self, serve_worktree_status)
            .when(with_workspace_service);
        b.method::<WorktreeResult, _, _>(&self, serve_worktree_result)
            .when(with_workspace_service);
        b.method::<WorktreePublish, _, _>(&self, serve_worktree_publish)
            .when(with_workspace_service);
        b.method::<WorktreeMerge, _, _>(&self, serve_worktree_merge)
            .when(with_workspace_service);
        b.method::<WorktreeRemove, _, _>(&self, serve_worktree_remove)
            .when(with_workspace_service);
        b.method::<WorktreeRecover, _, _>(&self, serve_worktree_recover)
            .when(with_workspace_service);
        b.method::<WorktreeArchive, _, _>(&self, serve_worktree_archive)
            .when(with_workspace_service);
        Ok(())
    }
}

// ── roster ────────────────────────────────────────────────────────────────

extension_value!(Roster, "roster");

served!(
    Roster,
    AgentsList,
    "querymt/agents/list",
    serve_agents_list,
    |h, req| h.handle_ext_agents_list(req)
);
served!(
    Roster,
    AgentsAdd,
    "querymt/agents/add",
    serve_agents_add,
    |h, req| h.handle_ext_agents_add(req)
);
served!(
    Roster,
    AgentsRemove,
    "querymt/agents/remove",
    serve_agents_remove,
    |h, req| h.handle_ext_agents_remove(req)
);

impl Extension for Roster {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.method::<AgentsList, _, _>(&self, serve_agents_list)
            .when(always);
        b.method::<AgentsAdd, _, _>(&self, serve_agents_add)
            .when(always);
        b.method::<AgentsRemove, _, _>(&self, serve_agents_remove)
            .when(always);
        let _ = b.notification::<AgentsChanged>();
        let _ = b.notification::<DelegationUpdate>();
        Ok(())
    }
}

// ── profiles ──────────────────────────────────────────────────────────────

/// The profile methods, and the `SessionHost` of the profile host.
pub(crate) struct Profiles {
    session_host: Arc<ProfileSessionHost>,
}

impl Profiles {
    const ID: ExtensionId = ExtensionId::new("profiles");
}

served!(
    Profiles,
    ProfilesList,
    "querymt/profiles",
    serve_profiles,
    |h, req| h.handle_ext_profiles(req)
);
served!(
    Profiles,
    ProfileAgents,
    "querymt/profile/agents",
    serve_profile_agents,
    |h, req| h.handle_ext_profile_agents(req)
);
served!(
    Profiles,
    ProfileSetActive,
    "querymt/profile/setActive",
    serve_profile_set_active,
    |h, req| h.handle_ext_set_active_profile(req)
);
served!(
    Profiles,
    SetDelegateModel,
    "querymt/session/setDelegateModel",
    serve_set_delegate_model,
    |h, req| h.handle_ext_set_delegate_model(req)
);
served!(
    Profiles,
    DelegateModels,
    "querymt/session/delegateModels",
    serve_delegate_models,
    |h, req| h.handle_ext_delegate_models(req)
);

impl Extension for Profiles {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.method::<ProfilesList, _, _>(&self, serve_profiles)
            .when(with_profiles_or_mesh);
        b.method::<ProfileAgents, _, _>(&self, serve_profile_agents)
            .when(with_profiles);
        b.method::<ProfileSetActive, _, _>(&self, serve_profile_set_active)
            .when(with_profiles);
        // The two delegate-model handlers read the profile host of the
        // connection's runtime (`owner_delegate_models(self.profiles(), …)`),
        // which a profile's own runtime does not have.
        b.method::<SetDelegateModel, _, _>(&self, serve_set_delegate_model)
            .when(with_profiles_or_mesh)
            .session_scoped(|p| p.session_id());
        b.method::<DelegateModels, _, _>(&self, serve_delegate_models)
            .when(with_profiles_or_mesh)
            .session_scoped(|p| p.session_id());
        // The `SessionHost` of the profile host (design D3).
        let _ = b.notification_when::<DelegateModelsChanged>(with_profiles_or_mesh);
        b.report(|parts, rt| parts.features.profiles = rt.profiles().is_some());
        b.ports().session_host(self.session_host.clone());
        Ok(())
    }
}

// ── session hosts ─────────────────────────────────────────────────────────

/// Resolves a session through the profile host: the runtime of the profile
/// the session is bound to, or one of its delegates
/// (`LocalAgentHandle::bound_session_handle`).
pub(crate) struct ProfileSessionHost {
    profiles: ProfileRuntimeSlot,
    history: Arc<crate::agent::agent_config::AgentConfig>,
}

#[async_trait::async_trait]
impl SessionHost for ProfileSessionHost {
    async fn resolve(&self, session_id: &str) -> Result<Option<HostedSession>, Error> {
        let Some(profiles) = self.profiles.load_full().as_ref().clone() else {
            return Ok(None);
        };
        let Some(binding) = profiles.session_binding(session_id).await else {
            return Ok(None);
        };
        let runtime = profiles
            .runtime_for_profile(&binding.profile_id)
            .await
            .map_err(|err| {
                Error::internal_error().data(serde_json::json!({
                    "message": utils::format_prefixed_error_chain(
                        &format!("Failed to load profile '{}'", binding.profile_id),
                        &err,
                    ),
                    "profileId": binding.profile_id,
                    "sessionId": session_id,
                }))
            })?;
        let handle = runtime
            .session_handle(binding.agent_id.as_deref())
            .ok_or_else(|| {
                Error::invalid_params().data(serde_json::json!({
                    "message": "session is bound to an unknown delegate",
                    "sessionId": session_id,
                    "profileId": binding.profile_id,
                    "agentId": binding.agent_id,
                }))
            })?;
        let mut hosted = HostedSession::new(handle);
        hosted.profile_id = Some(binding.profile_id);
        hosted.agent_id = binding.agent_id;
        Ok(Some(hosted))
    }

    async fn resolve_loaded(&self, session_id: &str) -> Option<HostedSession> {
        let profiles = self.profiles.load_full().as_ref().clone()?;
        // Observe only: an unbuilt runtime holds no live actor.
        for runtime in profiles.materialized_runtimes().await {
            let handle = runtime.handle();
            let agent_id = |h: &LocalAgentHandle| h.config.provider.agent_id.clone();
            let delegates = handle.local_members();
            for candidate in std::iter::once(handle.clone()).chain(delegates) {
                if candidate.registry.lock().await.get(session_id).is_some() {
                    let mut hosted = HostedSession::new(candidate.clone());
                    hosted.profile_id = Some(runtime.metadata.id.clone());
                    if !Arc::ptr_eq(&candidate, &handle) {
                        hosted.agent_id = agent_id(&candidate);
                    }
                    return Some(hosted);
                }
            }
        }
        None
    }

    async fn adopt(&self, session_id: &str) -> Result<(), Error> {
        let Some(profiles) = self.profiles.load_full().as_ref().clone() else {
            return Ok(());
        };
        if profiles.session_binding(session_id).await.is_some() {
            return Ok(());
        }
        let exists = self
            .history
            .provider
            .history_store()
            .get_session(session_id)
            .await
            .map_err(|err| Error::internal_error().data(err.to_string()))?
            .is_some();
        if !exists {
            return Ok(());
        }
        profiles
            .adopt_unbound_session(session_id)
            .await
            .map_err(|err| {
                Error::internal_error().data(serde_json::json!({
                    "message": utils::format_prefixed_error_chain(
                        "Failed to bind session to a profile",
                        &err,
                    ),
                    "sessionId": session_id,
                }))
            })?;
        Ok(())
    }

    async fn forget(&self, session_id: &str) {
        if let Some(profiles) = self.profiles.load_full().as_ref().clone() {
            profiles.forget_session_binding(session_id).await;
        }
    }
}

/// Resolves a session that lives in a built local member of this runtime
/// (`LocalAgentHandle::member_hosting_session`).
pub(crate) struct MemberSessionHost {
    registry: Arc<Mutex<crate::agent::session_registry::SessionRegistry>>,
    config: Arc<crate::agent::agent_config::AgentConfig>,
}

#[async_trait::async_trait]
impl SessionHost for MemberSessionHost {
    async fn resolve(&self, session_id: &str) -> Result<Option<HostedSession>, Error> {
        Ok(self.resolve_loaded(session_id).await)
    }

    async fn resolve_loaded(&self, session_id: &str) -> Option<HostedSession> {
        if self.registry.lock().await.get(session_id).is_some() {
            return None;
        }
        let members: Vec<Arc<LocalAgentHandle>> = self
            .config
            .roster()
            .map(|roster| roster.snapshot().built_local().cloned().collect())
            .unwrap_or_default();
        for member in members {
            if member.registry.lock().await.get(session_id).is_some() {
                let mut hosted = HostedSession::new(member.clone());
                hosted.agent_id.clone_from(&member.config.provider.agent_id);
                return Some(hosted);
            }
        }
        None
    }
}

impl LocalAgentHandle {
    /// The extensions of a runtime built from a configuration, composed in
    /// place (design D14): the methods of every feature and the `SessionHost`
    /// providers of the profile host and of the built members.
    pub(crate) fn default_extensions(
        profiles: &ProfileRuntimeSlot,
        registry: &Arc<Mutex<crate::agent::session_registry::SessionRegistry>>,
        config: &Arc<crate::agent::agent_config::AgentConfig>,
        state: &FeatureState,
        extras: Vec<Arc<dyn Extension>>,
    ) -> InstalledExtensions {
        let mut builder = AgentRuntimeBuilder::new();
        let profile_host = Arc::new(ProfileSessionHost {
            profiles: profiles.clone(),
            history: config.clone(),
        });
        let member_host = Arc::new(MemberSessionHost {
            registry: registry.clone(),
            config: config.clone(),
        });
        let member_runtimes = Arc::new(BuiltMembers {
            config: config.clone(),
        });
        // What a member of this runtime is derived with (task 7.8): the
        // installers the extensions register on the `MemberInstaller` port,
        // in the order the parts were applied to a member: skills,
        // middleware, worktree, repository knowledge delivery, then the
        // mesh's part (which `build_root` lists first among the extensions
        // of the composition root). The port lists them in installation
        // order, so the extensions are installed in that order.
        use crate::agent::member_installers as members;
        let mut installs: Vec<Arc<dyn Extension>> = vec![Arc::new(Core), Arc::new(Sessions)];
        installs.extend(members::skills_installs(config));
        installs.extend(members::middleware_installs(config));
        installs.push(Arc::new(Worktree::of(config)));
        installs.extend(members::knowledge_installs(config));
        installs.extend([
            state.auth.clone() as Arc<dyn Extension>,
            state.models.clone(),
            state.recipes.clone(),
            Arc::new(Roster),
            Arc::new(Profiles {
                session_host: profile_host,
            }),
            Arc::new(super::ext_plugins::Plugins),
            Arc::new(Hosts {
                member_host,
                member_runtimes,
            }) as Arc<dyn Extension>,
            Arc::new(crate::acp::extension::Acp),
        ]);
        // What the composition root adds: the features that are not part of
        // the kernel (design D14).
        installs.extend(extras);
        for extension in installs {
            builder
                .extension(extension)
                .expect("the in-place extensions do not clash");
        }
        builder.build().expect("the in-place composition builds")
    }
}

/// The member runtimes of a runtime that has a roster: the members that
/// have been built. The delegation extension provides it from task 8.3.
struct BuiltMembers {
    config: Arc<crate::agent::agent_config::AgentConfig>,
}

impl crate::extension::MemberRuntimes for BuiltMembers {
    fn built(&self) -> Vec<Arc<LocalAgentHandle>> {
        self.config
            .roster()
            .map(|roster| roster.snapshot().built_local().cloned().collect())
            .unwrap_or_default()
    }
}

/// The `SessionHost` of the built members, after the profile host, and the
/// member runtimes port.
struct Hosts {
    member_host: Arc<MemberSessionHost>,
    member_runtimes: Arc<BuiltMembers>,
}

impl Extension for Hosts {
    fn id(&self) -> ExtensionId {
        ExtensionId::new("members")
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.ports().session_host(self.member_host.clone());
        b.ports().member_runtimes(self.member_runtimes.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::send_agent::SendAgent;
    use crate::test_utils::TestAgent;
    use serde_json::value::RawValue;

    async fn call(agent: &TestAgent, method: &str) -> Result<serde_json::Value, Error> {
        let params = RawValue::from_string("{}".into()).unwrap();
        agent
            .handle
            .ext_method(ExtRequest::new(method, Arc::from(params)))
            .await
            .map(|response| serde_json::from_str(response.0.get()).unwrap())
    }

    /// Covers agent-extensions / Unknown method name.
    #[tokio::test]
    async fn unknown_method_name() {
        let agent = TestAgent::new().await;
        let error = call(&agent, "querymt/doesNotExist").await.unwrap_err();
        assert_eq!(i32::from(error.code), -32601);
    }

    /// Covers agent-extensions / Removed placeholder methods.
    #[tokio::test]
    async fn removed_placeholder_methods() {
        let agent = TestAgent::new().await;
        for method in ["querymt/chat", "querymt/tokenCount"] {
            let error = call(&agent, method).await.unwrap_err();
            assert_eq!(i32::from(error.code), -32601, "{method}");
            assert!(!agent.handle.listed_extension_methods().contains(&method));
        }
    }

    /// The methods `ext_method_handler` matched and `get_capabilities` does
    /// not list are registered (`router_lists_what_the_report_lists` covers
    /// the listed ones), with a sample of the others.
    #[tokio::test]
    async fn every_served_method_is_registered() {
        let agent = TestAgent::new().await;
        for name in [
            "querymt/capabilities",
            "querymt/worktree/create",
            "querymt/worktree/list",
            "querymt/worktree/status",
            "querymt/worktree/result",
            "querymt/worktree/publish",
            "querymt/worktree/remove",
            "querymt/worktree/recover",
            "querymt/worktree/archive",
            "querymt/updatePlugins",
            "querymt/auth/account",
            "querymt/recipes/trustProvider",
            "querymt/session/undoStack",
        ] {
            // Registered, whether or not listed: the call reaches a handler
            // (here a handler's own answer, never method-not-found).
            if let Err(error) = call(&agent, name).await {
                assert_ne!(i32::from(error.code), -32601, "{name}");
            }
        }
    }

    /// The in-place hosts answer `None` for a session they do not hold, and
    /// the profile host for a runtime without profiles.
    #[tokio::test]
    async fn session_hosts_answer_none_for_an_unknown_session() {
        let agent = TestAgent::new().await;
        let hosts = agent.handle.ports().session_hosts();
        assert_eq!(hosts.len(), 2, "profiles, then the built members");
        for host in hosts {
            assert!(host.resolve("nobody").await.unwrap().is_none());
            assert!(host.resolve_loaded("nobody").await.is_none());
        }
    }

    /// A session of this runtime's own registry is not a member's session.
    #[tokio::test]
    async fn member_host_skips_a_session_the_runtime_holds() {
        let agent = TestAgent::new().await;
        let session_id = agent.create_session().await;
        let materialized = agent
            .handle
            .registry
            .lock()
            .await
            .get(&session_id)
            .is_some();
        assert!(!materialized, "a stored session has no actor yet");
        let members = &agent.handle.ports().session_hosts()[1];
        assert!(members.resolve(&session_id).await.unwrap().is_none());
    }

    /// Covers agent-extensions / Plugin update method is listed.
    #[tokio::test]
    async fn plugin_update_method_is_listed() {
        let agent = TestAgent::new().await;
        let listed = agent.handle.listed_extension_methods();
        let report = crate::control::capabilities::get_capabilities(&agent.handle);
        let expected = cfg!(feature = "plugin-loaders");
        assert_eq!(listed.contains(&"querymt/updatePlugins"), expected);
        assert_eq!(
            report.methods.iter().any(|m| m == "querymt/updatePlugins"),
            expected
        );
    }

    /// The invalid-params answer of every method whose state moved behind its
    /// extension (task 3.2) is the one its handler gave before: invalid-params
    /// with `{"error": <serde message>}`, except `querymt/modelInfo`, which
    /// answers the serialization error, and `querymt/auth/status`, which
    /// never rejected its parameters.
    #[tokio::test]
    async fn moved_methods_keep_their_invalid_params_answer() {
        let agent = TestAgent::new().await;
        let send = |method: &'static str, params: &'static str| {
            let agent = &agent;
            async move {
                agent
                    .handle
                    .ext_method(ExtRequest::new(
                        method,
                        Arc::from(RawValue::from_string(params.into()).unwrap()),
                    ))
                    .await
            }
        };

        // A number is valid JSON and fits no parameter struct. The message
        // names the struct, so each keeps the name it had in its handler.
        for (method, name) in [
            ("querymt/auth/start", "StartReq"),
            ("querymt/auth/complete", "CompleteReq"),
            ("querymt/auth/logout", "LogoutReq"),
            ("querymt/auth/setApiToken", "SetApiTokenReq"),
            ("querymt/auth/clearApiToken", "ClearApiTokenReq"),
            ("querymt/auth/setMethod", "SetMethodReq"),
            ("querymt/auth/account", "AccountReq"),
            ("querymt/refreshModels", "RefreshReq"),
            ("querymt/recipes/preview", "ReferenceParams"),
            ("querymt/recipes/add", "AddParams"),
            ("querymt/recipes/trustProvider", "TrustParams"),
            ("querymt/recipes/get", "IdParams"),
            ("querymt/recipes/remove", "IdParams"),
            ("querymt/recipes/download", "IdParams"),
            ("querymt/recipes/cancelDownload", "IdParams"),
        ] {
            let error = send(method, "5").await.expect_err(method);
            assert_eq!(error.code, Error::invalid_params().code, "{method}");
            let data = error.data.as_ref().expect(method);
            assert_eq!(
                data["error"],
                format!("invalid type: integer `5`, expected struct {name} at line 1 column 1"),
                "{method}"
            );
            assert_eq!(data.as_object().unwrap().len(), 1, "{method}: {data}");
        }

        let error = send("querymt/modelInfo", "5").await.expect_err("modelInfo");
        let expected = Error::from(crate::error::AgentError::Serialization(
            "invalid type: integer `5`, expected struct ModelInfoRequest at line 1 column 1".into(),
        ));
        assert_eq!(error.code, expected.code);
        assert_eq!(error.message, expected.message);

        // `status` reads its parameters leniently: any that do not fit mean
        // "no filter".
        for params in ["5", "[1]", r#"{"provider": 5}"#, "null", "{}"] {
            send("querymt/auth/status", params)
                .await
                .unwrap_or_else(|error| panic!("status with {params}: {error:?}"));
        }
    }

    /// Covers agent-extensions / Recovery method called outside a client
    /// connection: through the Rust API, without connection state, the two
    /// methods answer the denial of a connection without recovery support and
    /// not method-not-found.
    #[tokio::test]
    async fn recovery_method_called_outside_a_client_connection() {
        use crate::control::elicitation_recovery::{
            ELICITATION_RECOVERY_ATTACH_METHOD, ELICITATION_RECOVERY_DENIED_CODE,
            ELICITATION_RECOVERY_LIST_PENDING_METHOD, ElicitationRecoveryDenialReason,
            elicitation_recovery_denied,
        };
        let agent = TestAgent::new().await;
        let denied =
            elicitation_recovery_denied(ElicitationRecoveryDenialReason::InsecureTransport);
        for method in [
            ELICITATION_RECOVERY_LIST_PENDING_METHOD,
            ELICITATION_RECOVERY_ATTACH_METHOD,
        ] {
            let error = call(&agent, method).await.expect_err(method);
            assert_eq!(
                i32::from(error.code),
                ELICITATION_RECOVERY_DENIED_CODE,
                "{method}"
            );
            assert_ne!(error.code, Error::method_not_found().code, "{method}");
            assert_eq!(error.data, denied.data, "{method}");
        }
    }
}
