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
    InstalledExtensions, Method, SessionHost,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;

/// The parameters of a call, as text, and the session they name.
pub(crate) struct RawParams {
    raw: Box<RawValue>,
    session: Option<String>,
}

impl RawParams {
    fn session_id(&self) -> &str {
        self.session.as_deref().unwrap_or("")
    }

    fn into_request(self, method: &'static str) -> ExtRequest {
        ExtRequest::new(method, Arc::from(self.raw))
    }
}

impl<'de> Deserialize<'de> for RawParams {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        // What `acp/shared.rs` `querymt_session_id_from_request` read.
        let session = serde_json::from_str::<serde_json::Value>(raw.get())
            .ok()
            .and_then(|params| {
                params
                    .get("session_id")
                    .or_else(|| params.get("sessionId"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            });
        Ok(Self { raw, session })
    }
}

/// The text a handler answered.
pub(crate) struct RawReply(Arc<RawValue>);

impl Serialize for RawReply {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl From<ExtResponse> for RawReply {
    fn from(response: ExtResponse) -> Self {
        Self(response.0)
    }
}

/// The state of the extensions that own some: the extension values, shared
/// with the handle (see `LocalAgentHandle::feature_state`).
pub(crate) struct FeatureState {
    pub(crate) schedules: Arc<super::ext_schedules::Schedules>,
    pub(crate) auth: Arc<super::ext_auth::Auth>,
    pub(crate) models: Arc<super::ext_models::Models>,
    pub(crate) recipes: Arc<super::ext_recipes::Recipes>,
}

impl FeatureState {
    pub(crate) fn new(
        model_inventory: crate::model_inventory::ModelInventory,
        oauth_service: crate::auth::service::OAuthService,
    ) -> Self {
        Self {
            schedules: Arc::new(super::ext_schedules::Schedules::new()),
            auth: Arc::new(super::ext_auth::Auth::new(oauth_service)),
            models: Arc::new(super::ext_models::Models::new(model_inventory)),
            recipes: Arc::new(super::ext_recipes::Recipes::new()),
        }
    }
}

pub use super::ext_schedules::Schedules;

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

/// Whether a mesh is running. Design D4 has the profiles predicate ask an
/// `EndpointResolver` that is present and active; task 3.9 limited the
/// resolver to the scheduler, so this is recorded for the 3.13 report.
fn mesh_running(h: &LocalAgentHandle) -> bool {
    #[cfg(feature = "remote")]
    {
        h.mesh().is_some()
    }
    #[cfg(not(feature = "remote"))]
    {
        let _ = h;
        false
    }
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

extension_value!(Worktree, "worktree");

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

// Registered only with the mesh feature (3.6); without it: method-not-found.
#[cfg(feature = "remote")]
mod mesh_ext {
    use super::*;

    announced!(
        MeshNodesChanged,
        crate::acp::shared::QMT_NOTIFICATION_MESH_NODES_CHANGED
    );
    announced!(MeshJoined, crate::acp::shared::QMT_NOTIFICATION_MESH_JOINED);
    announced!(MeshLeft, crate::acp::shared::QMT_NOTIFICATION_MESH_LEFT);
    announced!(
        MeshPeerExpired,
        crate::acp::shared::QMT_NOTIFICATION_MESH_PEER_EXPIRED
    );
    announced!(
        MeshPeerAccessChanged,
        crate::acp::shared::QMT_NOTIFICATION_MESH_PEER_ACCESS_CHANGED
    );

    // ── mesh ──────────────────────────────────────────────────────────────────

    /// The mesh extension: its methods, and the `EndpointResolver` that says
    /// whether a mesh is active.
    pub(crate) struct Mesh {
        endpoints: Arc<crate::agent::remote::endpoints::MeshEndpoints>,
    }

    impl Mesh {
        const ID: ExtensionId = ExtensionId::new("mesh");

        pub(crate) fn new(config: &crate::agent::agent_config::AgentConfig) -> Self {
            let mesh = config.provider.mesh.clone();
            Self {
                endpoints: Arc::new(crate::agent::remote::endpoints::MeshEndpoints::new(mesh)),
            }
        }
    }

    served!(
        Mesh,
        MeshStatus,
        "querymt/mesh/status",
        serve_mesh_status,
        |h, req| h.handle_ext_mesh_status()
    );
    served!(
        Mesh,
        MeshJoin,
        "querymt/mesh/join",
        serve_mesh_join,
        |h, req| h.handle_ext_mesh_join(req)
    );
    served!(
        Mesh,
        MeshInspectInvite,
        "querymt/mesh/inspectInvite",
        serve_mesh_inspect_invite,
        |h, req| h.handle_ext_mesh_inspect_invite(req)
    );
    served!(
        Mesh,
        MeshLeave,
        "querymt/mesh/leave",
        serve_mesh_leave,
        |h, req| h.handle_ext_mesh_leave(req)
    );
    served!(
        Mesh,
        MeshNodes,
        "querymt/mesh/nodes",
        serve_mesh_nodes,
        |h, req| h.handle_ext_mesh_nodes()
    );
    served!(
        Mesh,
        MeshCreateInvite,
        "querymt/mesh/createInvite",
        serve_mesh_create_invite,
        |h, req| h.handle_ext_mesh_create_invite(req)
    );
    served!(
        Mesh,
        MeshListInvites,
        "querymt/mesh/listInvites",
        serve_mesh_list_invites,
        |h, req| h.handle_ext_mesh_list_invites()
    );
    served!(
        Mesh,
        MeshRevokeInvite,
        "querymt/mesh/revokeInvite",
        serve_mesh_revoke_invite,
        |h, req| h.handle_ext_mesh_revoke_invite(req)
    );

    /// A mesh access method: one type per name, all served by `handle_ext_mesh_access`.
    macro_rules! access_methods {
        ($( $method:ident, $serve:ident => $name:expr ),+ $(,)?) => {
            $( served!(Mesh, $method, $name, $serve, |h, req| h.handle_ext_mesh_access(req)); )+
        };
    }

    access_methods!(
        MeshProviderAccountUsage, serve_mesh_provider_account_usage => "querymt/mesh/providerAccountUsage",
        MeshGetPeerAccess, serve_mesh_get_peer_access => "querymt/mesh/getPeerAccess",
        MeshSetPeerAccess, serve_mesh_set_peer_access => "querymt/mesh/setPeerAccess",
        MeshClearPeerAccess, serve_mesh_clear_peer_access => "querymt/mesh/clearPeerAccess",
        MeshSetPeerQuota, serve_mesh_set_peer_quota => "querymt/mesh/setPeerQuota",
        MeshResetPeerQuota, serve_mesh_reset_peer_quota => "querymt/mesh/resetPeerQuota",
    );

    impl Extension for Mesh {
        fn id(&self) -> ExtensionId {
            Self::ID
        }

        fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
            b.ports().endpoint_resolver(self.endpoints.clone())?;
            b.method::<MeshStatus, _, _>(&self, serve_mesh_status)
                .when(always);
            b.method::<MeshJoin, _, _>(&self, serve_mesh_join)
                .when(always);
            b.method::<MeshInspectInvite, _, _>(&self, serve_mesh_inspect_invite)
                .when(always);
            b.method::<MeshLeave, _, _>(&self, serve_mesh_leave)
                .when(always);
            b.method::<MeshNodes, _, _>(&self, serve_mesh_nodes)
                .when(always);
            b.method::<MeshCreateInvite, _, _>(&self, serve_mesh_create_invite)
                .when(always);
            b.method::<MeshListInvites, _, _>(&self, serve_mesh_list_invites)
                .when(always);
            b.method::<MeshRevokeInvite, _, _>(&self, serve_mesh_revoke_invite)
                .when(always);
            // Listed while the runtime has a mesh access store.
            let access = LocalAgentHandle::has_mesh_access_store;
            b.method::<MeshProviderAccountUsage, _, _>(&self, serve_mesh_provider_account_usage)
                .when(access);
            b.method::<MeshGetPeerAccess, _, _>(&self, serve_mesh_get_peer_access)
                .when(access);
            b.method::<MeshSetPeerAccess, _, _>(&self, serve_mesh_set_peer_access)
                .when(access);
            b.method::<MeshClearPeerAccess, _, _>(&self, serve_mesh_clear_peer_access)
                .when(access);
            b.method::<MeshSetPeerQuota, _, _>(&self, serve_mesh_set_peer_quota)
                .when(access);
            b.method::<MeshResetPeerQuota, _, _>(&self, serve_mesh_reset_peer_quota)
                .when(access);
            let _ = b.notification::<MeshNodesChanged>();
            let _ = b.notification::<MeshJoined>();
            let _ = b.notification::<MeshLeft>();
            let _ = b.notification::<MeshPeerExpired>();
            let _ = b.notification_when::<MeshPeerAccessChanged>(access);
            b.report(|parts, rt| {
                let mesh = rt.mesh();
                let mesh_enabled = mesh.is_some();
                if let Some(mesh) = mesh.as_ref() {
                    parts.agent.kind = "mesh".to_string();
                    parts.transport.mesh_transport = match mesh.transport_mode() {
                        crate::agent::remote::MeshTransportMode::Lan => "lan",
                        crate::agent::remote::MeshTransportMode::Iroh => "iroh",
                        crate::agent::remote::MeshTransportMode::Composite => "multi",
                    }
                    .to_string();
                    parts.features.mesh_invites =
                        mesh.invite_store().is_some() && mesh.is_iroh_transport_internal();
                }
                parts.transport.mesh = mesh_enabled;
                parts.features.mesh = mesh_enabled;
                parts.features.mesh_leave_forget = mesh_enabled;
                if rt.has_mesh_access_store() {
                    parts.mesh_access_version = Some(1);
                }
            });
            Ok(())
        }
    }

    // ── remote sessions ───────────────────────────────────────────────────────

    extension_value!(RemoteSessions, "remote_sessions");

    served!(
        RemoteSessions,
        RemoteSessionsList,
        "querymt/remote/sessions",
        serve_remote_sessions,
        |h, req| h.handle_ext_remote_sessions(req)
    );
    served!(
        RemoteSessions,
        RemoteCreateSession,
        "querymt/remote/createSession",
        serve_remote_create_session,
        |h, req| h.handle_ext_remote_create_session(req)
    );
    served!(
        RemoteSessions,
        RemoteAttachSession,
        "querymt/remote/attachSession",
        serve_remote_attach_session,
        |h, req| h.handle_ext_remote_attach_session(req)
    );
    served!(
        RemoteSessions,
        RemoteDismissSession,
        "querymt/remote/dismissSession",
        serve_remote_dismiss_session,
        |h, req| h.handle_ext_remote_dismiss_session(req)
    );

    impl Extension for RemoteSessions {
        fn id(&self) -> ExtensionId {
            Self::ID
        }

        fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
            b.method::<RemoteSessionsList, _, _>(&self, serve_remote_sessions)
                .when(always);
            b.method::<RemoteCreateSession, _, _>(&self, serve_remote_create_session)
                .when(always);
            // The session a connection attaches: the transport attaches it after
            // the call. The handler installs the attachment on the connection's
            // runtime.
            b.method::<RemoteAttachSession, _, _>(&self, serve_remote_attach_session)
                .when(always)
                .session_scoped(|p| p.session_id());
            b.method::<RemoteDismissSession, _, _>(&self, serve_remote_dismiss_session)
                .when(always);
            b.report(|parts, _| parts.features.remote_sessions = true);
            Ok(())
        }
    }
}

#[cfg(feature = "remote")]
pub(crate) use mesh_ext::{Mesh, RemoteSessions};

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
        #[allow(unused_mut)]
        let mut installs: Vec<Arc<dyn Extension>> =
            vec![Arc::new(Core), Arc::new(Sessions), Arc::new(Worktree)];
        // Without the mesh feature the mesh is not part of the composition.
        #[cfg(feature = "remote")]
        installs.extend([
            Arc::new(Mesh::new(config)) as Arc<dyn Extension>,
            Arc::new(RemoteSessions),
        ]);
        installs.extend([
            state.schedules.clone() as Arc<dyn Extension>,
            state.auth.clone(),
            state.models.clone(),
            state.recipes.clone(),
            Arc::new(Roster),
            Arc::new(Profiles {
                session_host: profile_host,
            }),
            Arc::new(super::ext_plugins::Plugins),
            Arc::new(Hosts { member_host }) as Arc<dyn Extension>,
            Arc::new(crate::acp::extension::Acp),
        ]);
        for extension in installs {
            builder
                .extension(extension)
                .expect("the in-place extensions do not clash");
        }
        builder.build().expect("the in-place composition builds")
    }
}

/// The `SessionHost` of the built members, after the profile host.
struct Hosts {
    member_host: Arc<MemberSessionHost>,
}

impl Extension for Hosts {
    fn id(&self) -> ExtensionId {
        ExtensionId::new("members")
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.ports().session_host(self.member_host.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::send_agent::SendAgent;
    use crate::test_utils::TestAgent;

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
            "querymt/schedules/delete",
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

    /// Covers agent-extensions / Scheduler lease held by another process:
    /// the runtime starts without a scheduler, and the schedule methods answer
    /// as they did before the scheduler was an extension.
    #[tokio::test]
    async fn scheduler_lease_held_by_another_process() {
        let agent = TestAgent::new().await;
        let repo = agent
            .handle
            .config
            .schedule_repository
            .clone()
            .expect("the test storage has a schedule repository");
        assert!(
            repo.try_acquire_scheduler_lease("another-process", 600)
                .await
                .unwrap()
        );

        assert!(
            !agent
                .handle
                .schedules()
                .start_scheduler(&agent.handle)
                .await
        );
        assert!(agent.handle.schedules().scheduler().is_none());

        // Listing answers an empty list: no scheduler means no schedules.
        let listed = call(&agent, "querymt/schedules/list")
            .await
            .expect("list answers");
        assert_eq!(listed["schedules"], serde_json::json!([]));
        // A schedule cannot be created without a scheduler.
        let params = RawValue::from_string(
            serde_json::json!({
                "session_id": "no-such-session",
                "prompt": "p",
                "trigger": {"type": "interval", "seconds": 60},
            })
            .to_string(),
        )
        .unwrap();
        let error = agent
            .handle
            .ext_method(ExtRequest::new(
                "querymt/schedules/create",
                Arc::from(params),
            ))
            .await
            .expect_err("no session, no scheduler");
        assert_ne!(error.code, Error::method_not_found().code);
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
            ("querymt/schedules/create", "CreateScheduleControlRequest"),
            ("querymt/schedules/list", "ListSchedulesControlRequest"),
            ("querymt/schedules/get", "GetScheduleControlRequest"),
            ("querymt/schedules/pause", "ScheduleActionControlRequest"),
            ("querymt/schedules/resume", "ScheduleActionControlRequest"),
            ("querymt/schedules/trigger", "ScheduleActionControlRequest"),
            ("querymt/schedules/delete", "ScheduleActionControlRequest"),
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
