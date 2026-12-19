//! The mesh as extensions: `Mesh` (the `querymt/mesh/*` methods and the ports
//! that tell the runtime about the mesh) and `RemoteSessions` (the
//! `querymt/remote/*` methods), built by factories that the composition root
//! lists (design D2, "Extensions the root adds before task 7.9").

use crate::handle::ext_mesh::ExtMeshInternalExt as _;
use crate::handle::ext_remote::ExtRemoteInternalExt as _;
use crate::handle::remote_mesh::RemoteMeshExt as _;
use crate::handle::remote_mesh::RemoteMeshInternalExt as _;
use crate::mesh_provider::SessionProviderMeshInternalExt as _;
use crate::session_exports::ExportedSessions;
use querymt_agent_config::config::MemberBuildSpec;
use querymt_agent_core::protocol::Error;
use querymt_agent_kernel::agent::AgentRuntime;
use querymt_agent_kernel::extension::{
    AgentRuntimeBuilder, CallCx, Extension, ExtensionEnv, ExtensionError, ExtensionFactory,
    ExtensionId, InstallError, MemberBuilder, MemberInstaller, Method, RawParams, RawReply,
    WeakAgentRuntime,
};
use std::sync::{Arc, Mutex};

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
            #[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
            #[allow(unused_variables, reason = "unused in some build configs")]
            let $req = params.into_request($name);
            $call.await.map(RawReply::from)
        }
    };
}

/// An extension notification type; the payload is open.
macro_rules! announced {
    ($ty:ident, $name:expr) => {
        pub(crate) struct $ty;

        impl querymt_agent_kernel::extension::Notification for $ty {
            const NAME: &'static str = $name;
            type Payload = serde_json::Value;
        }
    };
}

fn always(_: &AgentRuntime) -> bool {
    true
}

/// Listed while the runtime has a mesh access store.
fn access(h: &AgentRuntime) -> bool {
    h.has_mesh_access_store()
}

announced!(
    MeshNodesChanged,
    querymt_agent_protocol_types::names::QMT_NOTIFICATION_MESH_NODES_CHANGED
);
announced!(
    MeshJoined,
    querymt_agent_protocol_types::names::QMT_NOTIFICATION_MESH_JOINED
);
announced!(
    MeshLeft,
    querymt_agent_protocol_types::names::QMT_NOTIFICATION_MESH_LEFT
);
announced!(
    MeshPeerExpired,
    querymt_agent_protocol_types::names::QMT_NOTIFICATION_MESH_PEER_EXPIRED
);
announced!(
    MeshPeerAccessChanged,
    querymt_agent_protocol_types::names::QMT_NOTIFICATION_MESH_PEER_ACCESS_CHANGED
);

/// The factories of the mesh's extensions, in install order: the composition
/// root lists them before the extensions that ask the runtime for the mesh
/// (the scheduler reads the resolver that `Mesh` sets). A runtime composed
/// with them registers the mesh's [`MemberInstaller`]: the members it derives
/// are composed with the mesh's extensions and join the mesh the runtime has.
#[must_use]
pub fn factories() -> Vec<ExtensionFactory> {
    vec![
        Box::new(|env| Mesh::from_env(env, true) as Arc<dyn Extension>),
        Box::new(|_| Arc::new(RemoteSessions) as Arc<dyn Extension>),
    ]
}

/// The mesh's extensions as a member is composed with them: the same, and no
/// installer (a member derives no members).
fn member_factories() -> Vec<ExtensionFactory> {
    vec![
        Box::new(|env| Mesh::from_env(env, false) as Arc<dyn Extension>),
        Box::new(|_| Arc::new(RemoteSessions) as Arc<dyn Extension>),
    ]
}

/// The mesh's part of a derived member: its extensions, and the mesh the
/// runtime has once the member is built (so a mesh joined while the member
/// was being built is joined). A member built after the runtime left the mesh
/// has none.
struct MeshMember {
    remote: Arc<crate::attachments::RemoteState>,
}

impl MemberInstaller for MeshMember {
    fn install_member(
        &self,
        _member: &MemberBuildSpec,
        builder: &mut MemberBuilder,
    ) -> Result<(), InstallError> {
        for factory in member_factories() {
            builder.extension(factory);
        }
        let remote = self.remote.clone();
        builder.after_build(move |member| {
            let joined = remote
                .mesh
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(mesh) = joined {
                member.set_mesh_local(mesh);
            }
        });
        Ok(())
    }
}

/// The mesh extension: its methods, and the `EndpointResolver` that says
/// whether a mesh is active.
pub struct Mesh {
    endpoints: Arc<crate::endpoints::MeshEndpoints>,
    /// The local sessions of the runtime and what is published of them.
    exports: Arc<ExportedSessions>,
    /// What the mesh keeps about sessions hosted on other nodes: their
    /// attachments, the connect gates and cooldowns, the node cache.
    remote: Arc<crate::attachments::RemoteState>,
    /// The route to providers on other nodes, which the provider shares
    /// with its clones.
    route: Option<Arc<dyn querymt_agent_kernel::extension::ProviderRoute>>,
    /// The models of the peers, which the model inventory asks.
    models: Arc<crate::model_source::MeshModelSource>,
    /// Whether the runtime derives members, which the mesh composes with its
    /// extensions and joins to the mesh.
    installs_members: bool,
    /// The runtime this mesh was started in, which `stop` leaves the mesh of.
    runtime: Mutex<Option<WeakAgentRuntime>>,
}

impl Mesh {
    const ID: ExtensionId = ExtensionId::new("mesh");

    fn new(
        config: &querymt_agent_kernel::agent::agent_config::KernelContext,
        installs_members: bool,
    ) -> Self {
        let mesh = config.provider.mesh_state().mesh.clone();
        Self {
            endpoints: Arc::new(crate::endpoints::MeshEndpoints::new(mesh)),
            exports: Arc::default(),
            remote: Arc::default(),
            route: config.provider.provider_route(),
            models: Arc::default(),
            installs_members,
            runtime: Mutex::new(None),
        }
    }

    /// The mesh of a runtime: the one its factory made, or a new one for a
    /// runtime whose composition does not list the factory.
    pub(crate) fn of(handle: &AgentRuntime) -> Arc<Self> {
        handle
            .runtime_state()
            .get_or_init(|| Self::new(&handle.config, false))
    }

    /// What the factory does for the runtime of `env`: the resolver for the
    /// extensions after it, the task that marks attachments unverified after
    /// a lost connection. The mesh is left in `stop`. The model source is
    /// registered by `install` through the list port.
    fn from_env(env: &ExtensionEnv, installs_members: bool) -> Arc<Self> {
        let mesh = env
            .state
            .get_or_init(|| Self::new(&env.config, installs_members));
        env.state.set_endpoints(mesh.endpoints.clone());
        mesh.remote.spawn_disconnect_task(env.registry.clone());
        mesh
    }

    /// The models of the peers.
    pub(crate) fn models(&self) -> &Arc<crate::model_source::MeshModelSource> {
        &self.models
    }

    /// The state about sessions hosted on other nodes.
    pub(crate) fn remote(&self) -> &Arc<crate::attachments::RemoteState> {
        &self.remote
    }

    /// The sessions this node serves on its mesh.
    pub(crate) fn exports(&self) -> &Arc<ExportedSessions> {
        &self.exports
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

#[async_trait::async_trait]
impl Extension for Mesh {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.ports().endpoint_resolver(self.endpoints.clone())?;
        if let Some(route) = self.route.clone() {
            b.ports().provider_route(route)?;
        }
        b.ports().session_observer(self.exports.clone());
        b.ports().model_source(self.models.clone());
        if self.installs_members {
            b.ports().member_installer(Arc::new(MeshMember {
                remote: self.remote.clone(),
            }));
        }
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
                    crate::MeshTransportMode::Lan => "lan",
                    crate::MeshTransportMode::Iroh => "iroh",
                    crate::MeshTransportMode::Composite => "multi",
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

    /// Keeps the runtime, so that `stop` can leave the mesh of it.
    async fn start(&self, runtime: &WeakAgentRuntime) -> Result<(), ExtensionError> {
        *self.runtime.lock().unwrap_or_else(|e| e.into_inner()) = Some(runtime.clone());
        // The node manager answers a peer's delegate-model requests through
        // this runtime's method table.
        self.remote.owner_runtime.set(runtime.clone());
        Ok(())
    }

    /// Leaves the mesh: the runtime and its members drop their mesh handle.
    /// The mesh stops after the extensions that reach peers through it
    /// (delegation, the scheduler), which declare its resolver in `after`.
    async fn stop(&self) -> Result<(), ExtensionError> {
        self.remote.owner_runtime.clear();
        let runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .and_then(|runtime| runtime.upgrade());
        if let Some(runtime) = runtime {
            runtime.clear_mesh();
        }
        Ok(())
    }
}

// ── remote sessions ───────────────────────────────────────────────────────

/// The `querymt/remote/*` methods.
pub struct RemoteSessions;

impl RemoteSessions {
    const ID: ExtensionId = ExtensionId::new("remote_sessions");
}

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

/// A runtime handle composed with the mesh's extensions and no others: what
/// a composition root that lists only the mesh builds.
#[must_use]
pub fn handle_with_mesh(
    config: Arc<querymt_agent_kernel::agent::agent_config::KernelContext>,
) -> AgentRuntime {
    AgentRuntime::from_config_with(config, factories())
}

/// [`handle_with_mesh`] with the providers package's extensions before the
/// mesh's, as the composition root lists them: for the tests that read the
/// real model inventory (deviations.md DEV-131 point 7, tasks.md 11.4 point 4).
#[cfg(test)]
pub(crate) use with_models_tests::handle_with_mesh_and_models;

/// The one place of the mesh's `src` that names the providers package outside a test module
/// (the test-only edge of DEV-135); a module named `*_tests`, which the reference tools read
/// as test code.
#[cfg(test)]
mod with_models_tests {
    use super::*;

    pub(crate) fn handle_with_mesh_and_models(
        config: Arc<querymt_agent_kernel::agent::agent_config::KernelContext>,
    ) -> AgentRuntime {
        let mut extensions = querymt_agent_providers::extensions();
        extensions.extend(factories());
        AgentRuntime::from_config_with(config, extensions)
    }
}
