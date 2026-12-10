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
//! `control/capabilities.rs` `get_capabilities`. A method that
//! `get_capabilities` does not list has `when(never)` until task 3.4 lists it.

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

fn always(_: &LocalAgentHandle) -> bool {
    true
}

fn never(_: &LocalAgentHandle) -> bool {
    false
}

fn mesh_build(_: &LocalAgentHandle) -> bool {
    cfg!(feature = "remote")
}

fn with_profiles(h: &LocalAgentHandle) -> bool {
    h.profiles().is_some()
}

fn with_profiles_or_mesh(h: &LocalAgentHandle) -> bool {
    h.profiles().is_some() || h.has_mesh_access_store()
}

fn with_workspace_service(h: &LocalAgentHandle) -> bool {
    h.config.workspace_service().is_some()
}

fn with_session_lifecycle(h: &LocalAgentHandle) -> bool {
    h.supports_session_lifecycle_contract()
}

fn with_session_pins(h: &LocalAgentHandle) -> bool {
    h.config.provider.history_store().supports_session_pins()
}

fn with_session_naming(h: &LocalAgentHandle) -> bool {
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
        // `get_capabilities` lists only handoff and merge, and only with a
        // workspace service; the other eight are listed from task 3.4.
        b.method::<WorktreeCreate, _, _>(&self, serve_worktree_create)
            .when(never);
        b.method::<WorktreeHandoff, _, _>(&self, serve_worktree_handoff)
            .when(with_workspace_service);
        b.method::<WorktreeList, _, _>(&self, serve_worktree_list)
            .when(never);
        b.method::<WorktreeStatus, _, _>(&self, serve_worktree_status)
            .when(never);
        b.method::<WorktreeResult, _, _>(&self, serve_worktree_result)
            .when(never);
        b.method::<WorktreePublish, _, _>(&self, serve_worktree_publish)
            .when(never);
        b.method::<WorktreeMerge, _, _>(&self, serve_worktree_merge)
            .when(with_workspace_service);
        b.method::<WorktreeRemove, _, _>(&self, serve_worktree_remove)
            .when(never);
        b.method::<WorktreeRecover, _, _>(&self, serve_worktree_recover)
            .when(never);
        b.method::<WorktreeArchive, _, _>(&self, serve_worktree_archive)
            .when(never);
        Ok(())
    }
}

// ── mesh ──────────────────────────────────────────────────────────────────

extension_value!(Mesh, "mesh");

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
        b.method::<MeshStatus, _, _>(&self, serve_mesh_status)
            .when(mesh_build);
        b.method::<MeshJoin, _, _>(&self, serve_mesh_join)
            .when(mesh_build);
        b.method::<MeshInspectInvite, _, _>(&self, serve_mesh_inspect_invite)
            .when(mesh_build);
        b.method::<MeshLeave, _, _>(&self, serve_mesh_leave)
            .when(mesh_build);
        b.method::<MeshNodes, _, _>(&self, serve_mesh_nodes)
            .when(mesh_build);
        b.method::<MeshCreateInvite, _, _>(&self, serve_mesh_create_invite)
            .when(mesh_build);
        b.method::<MeshListInvites, _, _>(&self, serve_mesh_list_invites)
            .when(mesh_build);
        b.method::<MeshRevokeInvite, _, _>(&self, serve_mesh_revoke_invite)
            .when(mesh_build);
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
            .when(mesh_build);
        b.method::<RemoteCreateSession, _, _>(&self, serve_remote_create_session)
            .when(mesh_build);
        // The session a connection attaches: the transport attaches it after
        // the call. The handler installs the attachment on the connection's
        // runtime.
        b.method::<RemoteAttachSession, _, _>(&self, serve_remote_attach_session)
            .when(mesh_build)
            .session_scoped(|p| p.session_id());
        b.method::<RemoteDismissSession, _, _>(&self, serve_remote_dismiss_session)
            .when(mesh_build);
        Ok(())
    }
}

// ── schedules ─────────────────────────────────────────────────────────────

extension_value!(Schedules, "schedules");

served!(
    Schedules,
    SchedulesCreate,
    "querymt/schedules/create",
    serve_schedules_create,
    |h, req| h.handle_ext_schedule_create(req)
);
served!(
    Schedules,
    SchedulesList,
    "querymt/schedules/list",
    serve_schedules_list,
    |h, req| h.handle_ext_schedule_list(req)
);
served!(
    Schedules,
    SchedulesGet,
    "querymt/schedules/get",
    serve_schedules_get,
    |h, req| h.handle_ext_schedule_get(req)
);
served!(
    Schedules,
    SchedulesPause,
    "querymt/schedules/pause",
    serve_schedules_pause,
    |h, req| h.handle_ext_schedule_pause(req)
);
served!(
    Schedules,
    SchedulesResume,
    "querymt/schedules/resume",
    serve_schedules_resume,
    |h, req| h.handle_ext_schedule_resume(req)
);
served!(
    Schedules,
    SchedulesTrigger,
    "querymt/schedules/trigger",
    serve_schedules_trigger,
    |h, req| h.handle_ext_schedule_trigger(req)
);
served!(
    Schedules,
    SchedulesDelete,
    "querymt/schedules/delete",
    serve_schedules_delete,
    |h, req| h.handle_ext_schedule_delete(req)
);

impl Extension for Schedules {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.method::<SchedulesCreate, _, _>(&self, serve_schedules_create)
            .when(always);
        b.method::<SchedulesList, _, _>(&self, serve_schedules_list)
            .when(always);
        b.method::<SchedulesGet, _, _>(&self, serve_schedules_get)
            .when(always);
        b.method::<SchedulesPause, _, _>(&self, serve_schedules_pause)
            .when(always);
        b.method::<SchedulesResume, _, _>(&self, serve_schedules_resume)
            .when(always);
        b.method::<SchedulesTrigger, _, _>(&self, serve_schedules_trigger)
            .when(always);
        b.method::<SchedulesDelete, _, _>(&self, serve_schedules_delete)
            .when(always);
        Ok(())
    }
}

// ── auth ──────────────────────────────────────────────────────────────────

extension_value!(Auth, "auth");

served!(
    Auth,
    AuthStatus,
    "querymt/auth/status",
    serve_auth_status,
    |h, req| h.handle_ext_auth_status(req)
);
served!(
    Auth,
    AuthStart,
    "querymt/auth/start",
    serve_auth_start,
    |h, req| h.handle_ext_auth_start(req)
);
served!(
    Auth,
    AuthComplete,
    "querymt/auth/complete",
    serve_auth_complete,
    |h, req| h.handle_ext_auth_complete(req)
);
served!(
    Auth,
    AuthLogout,
    "querymt/auth/logout",
    serve_auth_logout,
    |h, req| h.handle_ext_auth_logout(req)
);
served!(
    Auth,
    AuthSetApiToken,
    "querymt/auth/setApiToken",
    serve_auth_set_api_token,
    |h, req| h.handle_ext_auth_set_api_token(req)
);
served!(
    Auth,
    AuthClearApiToken,
    "querymt/auth/clearApiToken",
    serve_auth_clear_api_token,
    |h, req| h.handle_ext_auth_clear_api_token(req)
);
served!(
    Auth,
    AuthSetMethod,
    "querymt/auth/setMethod",
    serve_auth_set_method,
    |h, req| h.handle_ext_auth_set_method(req)
);
served!(
    Auth,
    AuthAccount,
    "querymt/auth/account",
    serve_auth_account,
    |h, req| h.handle_ext_auth_account(req)
);

impl Extension for Auth {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.method::<AuthStatus, _, _>(&self, serve_auth_status)
            .when(always);
        b.method::<AuthStart, _, _>(&self, serve_auth_start)
            .when(always);
        b.method::<AuthComplete, _, _>(&self, serve_auth_complete)
            .when(always);
        b.method::<AuthLogout, _, _>(&self, serve_auth_logout)
            .when(always);
        b.method::<AuthSetApiToken, _, _>(&self, serve_auth_set_api_token)
            .when(always);
        b.method::<AuthClearApiToken, _, _>(&self, serve_auth_clear_api_token)
            .when(always);
        b.method::<AuthSetMethod, _, _>(&self, serve_auth_set_method)
            .when(always);
        b.method::<AuthAccount, _, _>(&self, serve_auth_account)
            .when(always);
        Ok(())
    }
}

// ── models ────────────────────────────────────────────────────────────────

extension_value!(Models, "models");

served!(
    Models,
    ModelsList,
    "querymt/models",
    serve_models,
    |h, req| h.handle_ext_models()
);
served!(
    Models,
    RefreshModels,
    "querymt/refreshModels",
    serve_refresh_models,
    |h, req| h.handle_ext_refresh_models(req)
);
served!(
    Models,
    ModelInfo,
    "querymt/modelInfo",
    serve_model_info,
    |h, req| h.handle_ext_model_info(req)
);

impl Extension for Models {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.method::<ModelsList, _, _>(&self, serve_models)
            .when(always);
        b.method::<RefreshModels, _, _>(&self, serve_refresh_models)
            .when(always);
        b.method::<ModelInfo, _, _>(&self, serve_model_info)
            .when(always);
        Ok(())
    }
}

// ── recipes ───────────────────────────────────────────────────────────────

extension_value!(Recipes, "recipes");

served!(
    Recipes,
    RecipesPreview,
    "querymt/recipes/preview",
    serve_recipes_preview,
    |h, req| h.handle_ext_recipes_preview(req)
);
served!(
    Recipes,
    RecipesAdd,
    "querymt/recipes/add",
    serve_recipes_add,
    |h, req| h.handle_ext_recipes_add(req)
);
served!(
    Recipes,
    RecipesGet,
    "querymt/recipes/get",
    serve_recipes_get,
    |h, req| h.handle_ext_recipes_get(req)
);
served!(
    Recipes,
    RecipesTrustProvider,
    "querymt/recipes/trustProvider",
    serve_recipes_trust_provider,
    |h, req| h.handle_ext_recipes_trust_provider(req)
);
served!(
    Recipes,
    RecipesRemove,
    "querymt/recipes/remove",
    serve_recipes_remove,
    |h, req| h.handle_ext_recipes_remove(req)
);
served!(
    Recipes,
    RecipesDownload,
    "querymt/recipes/download",
    serve_recipes_download,
    |h, req| h.handle_ext_recipes_download(req)
);
served!(
    Recipes,
    RecipesCancelDownload,
    "querymt/recipes/cancelDownload",
    serve_recipes_cancel_download,
    |h, req| h.handle_ext_recipes_cancel_download(req)
);

impl Extension for Recipes {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.method::<RecipesPreview, _, _>(&self, serve_recipes_preview)
            .when(always);
        b.method::<RecipesAdd, _, _>(&self, serve_recipes_add)
            .when(always);
        b.method::<RecipesRemove, _, _>(&self, serve_recipes_remove)
            .when(always);
        b.method::<RecipesGet, _, _>(&self, serve_recipes_get)
            .when(always);
        b.method::<RecipesTrustProvider, _, _>(&self, serve_recipes_trust_provider)
            .when(always);
        b.method::<RecipesDownload, _, _>(&self, serve_recipes_download)
            .when(always);
        b.method::<RecipesCancelDownload, _, _>(&self, serve_recipes_cancel_download)
            .when(always);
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
        b.ports().session_host(self.session_host.clone());
        Ok(())
    }
}

// ── plugins ───────────────────────────────────────────────────────────────

extension_value!(Plugins, "plugins");

served!(
    Plugins,
    UpdatePlugins,
    "querymt/updatePlugins",
    serve_update_plugins,
    |h, req| h.handle_ext_update_plugins()
);

impl Extension for Plugins {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        // Not listed by `get_capabilities` until task 3.4.
        b.method::<UpdatePlugins, _, _>(&self, serve_update_plugins)
            .when(never);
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
        let installs: Vec<Arc<dyn Extension>> = vec![
            Arc::new(Core),
            Arc::new(Sessions),
            Arc::new(Worktree),
            Arc::new(Mesh),
            Arc::new(RemoteSessions),
            Arc::new(Schedules),
            Arc::new(Auth),
            Arc::new(Models),
            Arc::new(Recipes),
            Arc::new(Roster),
            Arc::new(Profiles {
                session_host: profile_host,
            }),
            Arc::new(Plugins),
            Arc::new(Hosts { member_host }),
        ];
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
}
