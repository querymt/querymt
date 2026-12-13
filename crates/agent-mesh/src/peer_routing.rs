//! Delegates whose LLM calls run on a mesh peer: the routing actor, its table
//! and the two routing tools, built before the root and given to
//! `delegation::build_root` through `RootParts` (design D2, D9).

use crate::builtin_tools::{RouteDelegationToPeerTool, UseRemoteProviderTool};
use crate::handle::remote_mesh::RemoteMeshExt as _;
use crate::routing::{
    ResolvePeer, RouteTarget, RoutingActor, RoutingSnapshotHandle, SetProviderTarget,
    UnresolvePeer, new_routing_snapshot_handle,
};
use crate::{GetNodeInfo, MeshHandle, NodeInfo, PeerEvent, RemoteNodeManager};
use kameo::actor::{ActorRef, Spawn};
use querymt_agent_core::delegation::roster::AgentId;
use querymt_agent_runtime::agent::LocalAgentHandle;
use querymt_agent_runtime::extension::{MeshAttach, PeerRouting, RoutingTable};
use std::sync::Arc;

/// A delegate whose LLM calls run on a mesh peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerRoute {
    pub delegate: AgentId,
    pub peer: String,
}

/// The routing snapshot as the table delegation reads.
struct SnapshotTable(RoutingSnapshotHandle);

impl RoutingTable for SnapshotTable {
    fn resolved_provider_node(&self, agent_id: &str) -> Option<String> {
        let snapshot = self.0.load();
        let policy = snapshot.get(agent_id)?;
        if let RouteTarget::Peer(_) = &policy.provider_target {
            policy.resolved_provider_node_id.clone()
        } else {
            None
        }
    }
}

/// A mesh that a runtime built outside delegation (a profile's) attaches to.
/// Its members built later join through the mesh's `MemberInstaller`, which
/// the runtime has when it was composed with [`crate::extension::factories`]
/// (every runtime from `AgentBuilder::build` is).
pub struct MeshMembers(pub MeshHandle);

impl MeshAttach for MeshMembers {
    fn attach(&self, runtime: &LocalAgentHandle) {
        runtime.set_mesh(self.0.clone());
    }
}

/// Creates the routing actor when any delegate has a `peer`, and fills its
/// routes. Peers already visible in the mesh are resolved at once; the rest are
/// resolved by [`spawn_peer_event_resolver`] when they appear. Returns what
/// `RootParts::peer_routing` takes: the table and the two routing tools.
pub async fn setup_peer_routing(
    peer_delegates: &[PeerRoute],
    mesh: Option<&MeshHandle>,
) -> Option<PeerRouting> {
    if peer_delegates.is_empty() {
        return None;
    }
    let snapshot = new_routing_snapshot_handle();
    let actor = RoutingActor::spawn(RoutingActor::new(snapshot.clone()));

    for PeerRoute {
        delegate: delegate_id,
        peer: peer_name,
    } in peer_delegates
    {
        if let Err(e) = actor
            .ask(SetProviderTarget {
                agent_id: delegate_id.to_string(),
                target: RouteTarget::Peer(peer_name.clone()),
            })
            .await
        {
            log::warn!("RoutingActor: failed to set provider route for '{delegate_id}': {e:?}");
        }

        let Some(mesh) = mesh else { continue };
        if let Some(node_id) = mesh.resolve_peer_node_id(peer_name).await {
            log::info!(
                "peer_delegate '{delegate_id}': resolved peer '{peer_name}' → node_id={node_id} (routing table)"
            );
            if let Err(e) = actor
                .ask(ResolvePeer {
                    peer_name: peer_name.clone(),
                    node_id: node_id.to_string(),
                })
                .await
            {
                log::warn!("RoutingActor: failed to resolve peer '{peer_name}': {e:?}");
            }
        } else {
            log::warn!(
                "peer_delegate '{delegate_id}': peer '{peer_name}' not found in mesh at build time. \
                 Will be resolved eagerly on PeerEvent::Discovered."
            );
        }
    }
    if let Some(mesh) = mesh {
        spawn_peer_event_resolver(&actor, mesh.clone(), peer_delegates.to_vec());
    }
    Some(PeerRouting {
        table: Arc::new(SnapshotTable(snapshot)),
        tools: vec![
            Arc::new(RouteDelegationToPeerTool::new(actor.clone()))
                as Arc<dyn querymt_agent_runtime::tools::Tool>,
            Arc::new(UseRemoteProviderTool::new(actor))
                as Arc<dyn querymt_agent_runtime::tools::Tool>,
        ],
    })
}

/// Keeps the routing table current: resolves peers as they are discovered and
/// forgets them when they expire.
///
/// The loop holds the routing actor weakly: it is spawned before `build_root`,
/// so when the root is not built (or is dropped) the routing tools that hold
/// the actor are gone, the actor stops and the loop ends at its next event.
fn spawn_peer_event_resolver(
    actor: &ActorRef<RoutingActor>,
    mesh: MeshHandle,
    peer_delegates: Vec<PeerRoute>,
) {
    let weak_actor = actor.downgrade();
    tokio::spawn(async move {
        let mut rx = mesh.subscribe_peer_events();
        loop {
            let event = rx.recv().await;
            // Nothing holds the routing tools any more: no table to keep.
            let Some(actor) = weak_actor.upgrade() else {
                break;
            };
            match event {
                Ok(PeerEvent::Discovered(peer_id)) => {
                    let mut node_manager = None;
                    for scope in mesh.active_scopes() {
                        let per_peer_name = crate::scope::scoped_node_manager_for_peer(
                            &scope,
                            &peer_id.to_string(),
                        );
                        if let Ok(Some(nm)) =
                            mesh.lookup_actor::<RemoteNodeManager>(&per_peer_name).await
                        {
                            node_manager = Some(nm);
                            break;
                        }
                    }
                    let Some(node_manager) = node_manager else {
                        continue;
                    };
                    let node_info = match querymt_remote::request_timeout::ask::<
                        _,
                        _,
                        NodeInfo,
                        querymt_agent_runtime::error::AgentError,
                    >(
                        &mesh,
                        &node_manager,
                        &GetNodeInfo,
                        std::time::Duration::from_secs(3),
                        std::time::Duration::from_secs(3),
                    )
                    .await
                    {
                        Ok(info) => info,
                        Err(e) => {
                            log::debug!(
                                "RoutingActor PeerEvent handler: GetNodeInfo failed for {peer_id}: {e}"
                            );
                            continue;
                        }
                    };
                    for PeerRoute {
                        peer: peer_name, ..
                    } in &peer_delegates
                    {
                        if node_info.hostname == *peer_name
                            && let Err(e) = actor
                                .ask(ResolvePeer {
                                    peer_name: peer_name.clone(),
                                    node_id: node_info.node_id.to_string(),
                                })
                                .await
                        {
                            log::warn!("RoutingActor PeerEvent handler: ResolvePeer failed: {e:?}");
                        }
                    }
                }
                Ok(PeerEvent::Expired(peer_id)) => {
                    let node_id = peer_id.to_string();
                    if let Err(e) = actor
                        .ask(UnresolvePeer {
                            node_id: node_id.clone(),
                        })
                        .await
                    {
                        log::warn!(
                            "RoutingActor PeerEvent handler: UnresolvePeer failed for {node_id}: {e:?}"
                        );
                    }
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    log::warn!("RoutingActor PeerEvent handler: lagged, skipped {n} events");
                }
            }
        }
    });
}
