//! The local sessions a node serves on its mesh: the state of the mesh
//! extension that the session registry used to own (design D8, G10).
//!
//! The registry tells the mesh extension, through the `SessionObserver` list
//! port, of every local session it registers or removes. The extension keeps
//! that set here, whether or not a mesh exists, and publishes each session when
//! a mesh is set, withdraws them when the mesh is replaced, and publishes them
//! to a scope that is joined later.

use crate::MeshHandle;
use crate::scope::MeshScopeId;
use crate::session_gateway::{GatewaySlot, ServedSession, SessionGateway};
use querymt_agent_runtime::agent::local_session::{LocalSession, WeakLocalSession};
use querymt_agent_runtime::extension::SessionObserver;
use querymt_remote::MeshRuntimeHandle;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct SessionExports {
    mesh: Option<MeshHandle>,
    actors: HashMap<String, LocalSessionExport>,
}

struct LocalSessionExport {
    session: WeakLocalSession,
    /// Where code that holds the session finds its gateway.
    slot: Arc<GatewaySlot>,
    /// The gateway that serves the session on the mesh, from the first
    /// publication until the export is withdrawn.
    gateway: Option<ServedSession>,
}

impl LocalSessionExport {
    fn publish(
        &mut self,
        mesh: &MeshHandle,
        scopes: &[MeshScopeId],
    ) -> Vec<tokio::task::JoinHandle<()>> {
        let Some(session) = self.session.upgrade().filter(LocalSession::is_alive) else {
            return Vec::new();
        };
        // The gateway is created here, synchronously, so the node manager can
        // read its id straight after the session was registered (G6).
        let served = self.gateway.get_or_insert_with(|| {
            let served = SessionGateway::serve(mesh, &session);
            self.slot.set(Some(&served.gateway));
            served
        });
        if !served.gateway.is_alive() {
            // It stopped with its session: nothing is published again.
            return Vec::new();
        }
        served.published.publish(&served.gateway, scopes)
    }

    fn withdraw(&mut self) {
        if let Some(served) = self.gateway.take() {
            served.published.withdraw();
            self.slot.set(None);
            served.gateway.kill();
        }
    }
}

impl SessionExports {
    pub(crate) fn set_mesh(&mut self, mesh: Option<MeshHandle>) {
        if let Some(old) = &self.mesh
            && mesh
                .as_ref()
                .is_none_or(|new| !old.same_export_runtime(new))
        {
            for export in self.actors.values_mut() {
                export.withdraw();
            }
        }
        self.mesh = mesh;
        if let Some(mesh) = &self.mesh {
            let scopes = MeshRuntimeHandle::from(mesh.clone()).active_scopes();
            for export in self.actors.values_mut() {
                export.publish(mesh, &scopes);
            }
        }
    }

    pub(crate) fn publish_scope(
        &mut self,
        runtime: &MeshRuntimeHandle,
        scope: &MeshScopeId,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        let Some(mesh) = self
            .mesh
            .as_ref()
            .filter(|mesh| mesh.same_export_runtime(runtime.as_mesh_handle()))
        else {
            return Vec::new();
        };
        self.actors
            .iter_mut()
            .flat_map(|(_, export)| export.publish(mesh, std::slice::from_ref(scope)))
            .collect()
    }

    pub(crate) fn insert(&mut self, session: &LocalSession) {
        let id = session.session_id();
        if self
            .actors
            .get(id)
            .is_some_and(|export| export.session.same_actor(session))
        {
            return;
        }
        self.remove(id);
        let mut export = LocalSessionExport {
            session: session.downgrade(),
            slot: session.ext_or_insert_with(GatewaySlot::default),
            gateway: None,
        };
        if let Some(mesh) = &self.mesh {
            let scopes = MeshRuntimeHandle::from(mesh.clone()).active_scopes();
            export.publish(mesh, &scopes);
        }
        self.actors.insert(id.to_owned(), export);
    }

    pub(crate) fn remove(&mut self, id: &str) {
        if let Some(mut export) = self.actors.remove(id) {
            export.withdraw();
        }
    }
}

/// The exports of one runtime behind the mutex that the registry's observer
/// callbacks, the handle's mesh changes and the scope publication share. It is
/// a `SessionObserver`: the mesh extension provides it as such.
#[derive(Default)]
pub(crate) struct ExportedSessions {
    exports: parking_lot::Mutex<SessionExports>,
}

impl ExportedSessions {
    pub(crate) fn lock(&self) -> parking_lot::MutexGuard<'_, SessionExports> {
        self.exports.lock()
    }
}

impl SessionObserver for ExportedSessions {
    fn session_registered(&self, session: &LocalSession) {
        self.exports.lock().insert(session);
    }

    fn session_removed(&self, session_id: &str) {
        self.exports.lock().remove(session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extension::Mesh;
    use crate::handle::remote_mesh::RemoteMeshExt as _;
    use crate::scope::scoped_session;
    use crate::test_helpers::fixtures::{AgentConfigFixture, get_test_mesh};
    use kameo::actor::{ActorRef, Spawn};
    use querymt_agent_runtime::agent::session_actor::SessionActor;
    use querymt_agent_runtime::agent::session_registry::register_prepared_session;

    fn spawn_actor(
        config: &std::sync::Arc<querymt_agent_runtime::agent::agent_config::AgentConfig>,
    ) -> ActorRef<SessionActor> {
        let runtime = querymt_agent_runtime::agent::core::SessionRuntime::new(
            None,
            HashMap::new(),
            querymt_agent_runtime::agent::core::McpToolState::empty(),
        );
        SessionActor::spawn(SessionActor::new(
            config.clone(),
            "test-session".to_string(),
            runtime,
        ))
    }

    #[tokio::test]
    async fn registry_withdraws_current_names_and_late_finalization_cannot_republish() {
        let f = AgentConfigFixture::new().await;
        let handle = crate::extension::handle_with_mesh(f.config.clone());
        let mesh = get_test_mesh().await;
        let runtime = MeshRuntimeHandle::from(mesh.clone());
        let prepared = handle
            .session_materializer
            .prepare_new_session(
                querymt_agent_runtime::acp::protocol::NewSessionRequest::new(
                    std::path::PathBuf::new(),
                ),
            )
            .await
            .unwrap();
        let id = &prepared.session_id;
        let name = scoped_session(&MeshScopeId::lan_default(), id);
        let scope = MeshScopeId::Iroh {
            mesh_id: "registry-export-fixture".into(),
        };
        let extra = scoped_session(&scope, id);
        handle.set_mesh(mesh.clone());
        register_prepared_session(&handle.registry, &prepared).await;
        assert!(mesh.has_re_register_fn(&name));
        let mut registry = handle.registry.lock().await;
        Mesh::of(&handle)
            .exports()
            .lock()
            .publish_scope(&runtime, &scope);
        assert!(mesh.has_re_register_fn(&extra));
        handle.clear_mesh(); // Works even while the registry is contended.
        assert!(!mesh.has_re_register_fn(&name));
        assert!(!mesh.has_re_register_fn(&extra));
        handle.set_mesh(mesh.clone());
        assert!(mesh.has_re_register_fn(&name));
        assert!(registry.remove_local_if_same_actor(id, prepared.actor_ref.id()));
        Mesh::of(&handle)
            .exports()
            .lock()
            .publish_scope(&runtime, &scope);
        drop(registry);
        handle
            .session_materializer
            .finalize_session(&prepared)
            .await
            .unwrap();
        assert!(!mesh.has_re_register_fn(&name));
        assert!(!mesh.has_re_register_fn(&extra));
    }

    #[tokio::test]
    async fn registry_republishes_existing_session_after_scope_rejoin() {
        let f = AgentConfigFixture::new().await;
        let mesh = get_test_mesh().await;
        let runtime = MeshRuntimeHandle::from(mesh.clone());
        let mesh_id = "registry-rejoin-fixture";
        let scope = MeshScopeId::Iroh {
            mesh_id: mesh_id.into(),
        };
        let state = mesh.mesh_state_store().unwrap();
        state
            .write()
            .upsert_hosted_mesh(mesh_id.into(), None, None)
            .unwrap();

        let actor = spawn_actor(&f.config);
        let id = "registry-rejoin-session";
        let name = scoped_session(&scope, id);
        let mut exports = SessionExports::default();
        exports.set_mesh(Some(mesh.clone()));
        exports.insert(&LocalSession::new(id, actor.clone()));
        assert!(mesh.has_re_register_fn(&name));
        assert!(mesh.leave_iroh_scope(mesh_id).unwrap());
        assert!(!mesh.has_re_register_fn(&name));

        mesh.join_iroh_scope(mesh_id, Vec::new());
        assert!(mesh.active_scopes().contains(&scope));
        assert_eq!(exports.publish_scope(&runtime, &scope).len(), 1);
        assert!(mesh.has_re_register_fn(&name));
        assert!(exports.publish_scope(&runtime, &scope).is_empty());
        assert!(mesh.leave_iroh_scope(mesh_id).unwrap());
        exports.remove(id);
    }

    /// A publication that races the gateway's withdrawal (the session stopped
    /// between the export's liveness check and the registration) registers
    /// nothing: a withdrawal is final.
    #[tokio::test]
    async fn publication_after_the_withdrawal_registers_nothing() {
        let f = AgentConfigFixture::new().await;
        let mesh = get_test_mesh().await;
        let id = "withdrawn-gateway-session";
        let scope = MeshScopeId::lan_default();
        let name = scoped_session(&scope, id);
        let actor = spawn_actor(&f.config);
        let session = LocalSession::new(id, actor.clone());
        let served = SessionGateway::serve(mesh, &session);
        assert_eq!(
            served
                .published
                .publish(&served.gateway, std::slice::from_ref(&scope))
                .len(),
            1
        );
        assert!(mesh.has_re_register_fn(&name));

        served.published.withdraw();
        assert!(!mesh.has_re_register_fn(&name));
        assert!(
            served
                .published
                .publish(&served.gateway, std::slice::from_ref(&scope))
                .is_empty()
        );
        assert!(!mesh.has_re_register_fn(&name));
        served.gateway.kill();
        actor.kill();
    }

    /// A session loaded on a node that is in no mesh is served once the node
    /// joins one.
    #[tokio::test]
    async fn session_loaded_before_the_mesh_was_joined() {
        let f = AgentConfigFixture::new().await;
        let handle = crate::extension::handle_with_mesh(f.config.clone());
        let mesh = get_test_mesh().await;
        let prepared = handle
            .session_materializer
            .prepare_new_session(
                querymt_agent_runtime::acp::protocol::NewSessionRequest::new(
                    std::path::PathBuf::new(),
                ),
            )
            .await
            .unwrap();
        let id = prepared.session_id.clone();
        let name = scoped_session(&MeshScopeId::lan_default(), &id);
        register_prepared_session(&handle.registry, &prepared).await;
        assert!(
            !mesh.has_re_register_fn(&name),
            "a node in no mesh publishes nothing"
        );

        handle.set_mesh(mesh.clone());
        assert!(mesh.has_re_register_fn(&name));
        let gateway = handle
            .registry
            .lock()
            .await
            .get(&id)
            .and_then(|session| session.local())
            .and_then(|session| session.ext::<GatewaySlot>())
            .and_then(|slot| slot.get())
            .expect("the session has a gateway once the mesh is set");
        assert!(
            !mesh
                .inbound_router()
                .registered_messages(gateway.id())
                .is_empty(),
            "the session's requests are routed on the gateway's id"
        );
        // A peer (the test mesh grants itself Full access) sends a request.
        use querymt_remote::mesh_ingress::MeshIngress;
        let response = mesh
            .inbound_router()
            .handle_v1(
                *mesh.peer_id(),
                kameo::remote::messaging::SwarmRequest::Ask {
                    actor_id: gateway.id(),
                    actor_remote_id: <SessionGateway as kameo::remote::RemoteActor>::REMOTE_ID
                        .into(),
                    message_remote_id: <SessionGateway as kameo::remote::RemoteMessage<
                        crate::wire::GetMode,
                    >>::REMOTE_ID
                        .into(),
                    payload: rmp_serde::to_vec_named(&crate::wire::GetMode {
                        session_id: id.clone(),
                    })
                    .unwrap(),
                    mailbox_timeout: None,
                    reply_timeout: None,
                    immediate: false,
                },
            )
            .await;
        assert!(
            matches!(
                response,
                Ok(kameo::remote::messaging::SwarmResponse::Ask(Ok(_)))
            ),
            "{response:?}"
        );
        handle.clear_mesh();
        assert!(!mesh.has_re_register_fn(&name));
        assert!(
            mesh.inbound_router()
                .registered_messages(gateway.id())
                .is_empty(),
            "a withdrawn gateway has no routes"
        );
    }
}
