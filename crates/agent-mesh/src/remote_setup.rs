//! Config-driven mesh bootstrap and remote agent registration.
//!
//! This module publishes local mesh actors and registers configured remote
//! agents against an already-started mesh runtime.
//!
//! All functionality is feature-gated behind `#[cfg(feature = "remote")]`.

use crate::handle::remote_mesh::RemoteMeshInternalExt as _;
use crate::scope::{
    scoped_node_manager, scoped_node_manager_for_peer, scoped_provider_catalog,
    scoped_provider_host,
};
use anyhow::Result;
use querymt_agent_config::config::RemoteAgentConfig;
use querymt_agent_core::delegation::roster::{AgentId, AgentInfo, RemoteMember};
use querymt_remote::{MeshRuntimeHandle, ProviderShare};
use std::sync::Arc;

/// Keepalive refs for local mesh actors registered after an agent is built.
#[derive(Clone)]
pub struct LocalMeshActorRefs {
    pub node_manager: kameo::actor::ActorRef<crate::RemoteNodeManager>,
    pub provider_share: ProviderShare,
}

/// Whether the local mesh actors are published under `scope`, read from the
/// mesh's own registrations: a leave's teardown withdraws them, so there is
/// no separate record to keep in step.
pub(crate) fn local_mesh_actors_published(
    mesh: &crate::MeshHandle,
    scope: &crate::scope::MeshScopeId,
) -> bool {
    let peer_id = mesh.peer_id();
    [
        scoped_node_manager(scope),
        scoped_node_manager_for_peer(scope, peer_id),
        scoped_provider_host(scope, peer_id),
        scoped_provider_catalog(scope, peer_id),
    ]
    .iter()
    .all(|name| mesh.has_re_register_fn(name))
}

pub async fn register_local_mesh_actor_scope(
    mesh: &crate::MeshHandle,
    actor_refs: &LocalMeshActorRefs,
    scope: &crate::scope::MeshScopeId,
) {
    let runtime = MeshRuntimeHandle::from(mesh.clone());

    let node_name = scoped_node_manager(scope);
    runtime
        .register_actor(actor_refs.node_manager.clone(), node_name.clone())
        .await;
    log::info!("RemoteNodeManager registered in DHT as '{}'", node_name);

    let per_peer_name = scoped_node_manager_for_peer(scope, mesh.peer_id());
    runtime
        .register_actor(actor_refs.node_manager.clone(), per_peer_name.clone())
        .await;
    log::info!(
        "RemoteNodeManager also registered in DHT as '{}'",
        per_peer_name
    );

    actor_refs
        .provider_share
        .register_scope(&runtime, scope)
        .await;
}

/// Spawn and register the local mesh-facing actors for an already-built agent.
///
/// This is the post-build step needed when the caller already has a live
/// `AgentRuntime` with mesh attached and wants to advertise local session and
/// provider services to peers.
pub async fn spawn_and_register_local_mesh_actors(
    handle: &querymt_agent_kernel::agent::AgentRuntime,
    mesh: &crate::MeshHandle,
) -> LocalMeshActorRefs {
    spawn_and_register_local_mesh_actors_with_name(handle, mesh, None).await
}

/// Like [`spawn_and_register_local_mesh_actors`] but overrides the node name
/// advertised to mesh peers (useful on mobile where OS hostname is "unknown").
pub async fn spawn_and_register_local_mesh_actors_with_name(
    handle: &querymt_agent_kernel::agent::AgentRuntime,
    mesh: &crate::MeshHandle,
    node_name: Option<String>,
) -> LocalMeshActorRefs {
    let actor_refs = spawn_local_mesh_actors_with_name(handle, mesh, node_name).await;
    let runtime = MeshRuntimeHandle::from(mesh.clone());
    for scope in runtime.active_scopes() {
        register_local_mesh_actor_scope(mesh, &actor_refs, &scope).await;
    }
    actor_refs
}

/// Spawn the local mesh-facing actors without publishing them in any scope:
/// the agent publishes each scope under that mesh's gate.
pub(crate) async fn spawn_local_mesh_actors_with_name(
    handle: &querymt_agent_kernel::agent::AgentRuntime,
    mesh: &crate::MeshHandle,
    node_name: Option<String>,
) -> LocalMeshActorRefs {
    handle.local_models().ensure_local_refresh().await;
    use crate::RemoteNodeManager;
    use kameo::actor::Spawn;

    let node_manager = RemoteNodeManager::new(
        handle.config.clone(),
        handle.registry.clone(),
        handle.session_materializer.clone(),
        Some(mesh.clone()),
        handle.ports().schedule_control().cloned(),
    )
    .with_session_hosts(handle.ports().session_hosts())
    .with_profile_host(handle.ports().profile_host().cloned())
    .with_runtime(handle.remote_state().owner_runtime.clone());
    let node_manager = match node_name.clone() {
        Some(name) => node_manager.with_node_name(name),
        None => node_manager,
    };
    let node_manager_ref = RemoteNodeManager::spawn(node_manager);
    let (router, store) = (mesh.inbound_router(), mesh.quota_store());
    RemoteNodeManager::register_guarded_discovery(router, store.clone(), &node_manager_ref);
    crate::handle::ext_mesh::register_peer_access_read(
        router,
        store.clone(),
        &node_manager_ref,
        handle,
        mesh,
    );

    let provider_backend = crate::provider_host_backend::provider_backend_with_models(
        handle.config.clone(),
        handle.local_models(),
    );
    let catalog = crate::provider_catalog_backend::AgentProviderCatalogBackend::new(
        handle.config.clone(),
        handle.local_models(),
        mesh.peer_id().to_string(),
        node_name,
    );
    LocalMeshActorRefs {
        node_manager: node_manager_ref,
        provider_share: ProviderShare::new(provider_backend, Arc::new(catalog)),
    }
}

/// The data of the members for `[[remote_agents]]`, without contacting any
/// peer: a member is listed whether or not its peer is reachable, and the node
/// is resolved when a delegation needs it. The owner id in a configured peer
/// address (`/p2p/<id>`) is kept as a fallback for that resolution. The caller
/// makes the members (`Member::built(info, MemberOrigin::Config,
/// MemberAgent::Remote(remote))`), in this order.
pub fn remote_members_from_config(
    remotes: &[RemoteAgentConfig],
    peers: &[querymt_agent_config::config::MeshPeerConfig],
) -> Result<Vec<(AgentInfo, RemoteMember)>> {
    use libp2p::multiaddr::Protocol;

    let peer_map: std::collections::HashMap<&str, &str> = peers
        .iter()
        .map(|p| (p.name.as_str(), p.addr.as_str()))
        .collect();

    let mut members = Vec::new();
    for remote in remotes {
        let Some(peer_addr) = peer_map.get(remote.peer.as_str()) else {
            log::warn!(
                "remote_agent '{}' references unknown peer '{}'; skipping",
                remote.id,
                remote.peer
            );
            continue;
        };
        // A terminal /p2p address component identifies the owner without a
        // name resolver.
        let node_id = peer_addr
            .parse::<libp2p::Multiaddr>()
            .ok()
            .and_then(|addr| match addr.iter().last()? {
                Protocol::P2p(peer_id) => Some(crate::NodeId::from_peer_id(peer_id).to_string()),
                _ => None,
            });
        let info = AgentInfo {
            isolation: Default::default(),
            id: AgentId::try_from(remote.id.as_str())?,
            name: remote.name.clone(),
            description: remote.description.clone(),
            capabilities: remote.capabilities.clone(),
            required_capabilities: vec![],
            meta: None,
        };
        members.push((info, RemoteMember::new(remote.peer.clone(), node_id)));
    }
    Ok(members)
}
