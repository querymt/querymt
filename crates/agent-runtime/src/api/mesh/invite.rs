//! Invite admission flow for attaching a running mesh handle to a remote mesh.

use anyhow::{Result, anyhow};

use crate::agent::remote::MeshScopeId;

use crate::agent::remote::admission::{AdmissionError, AdmissionSave, settle_admission_save};

/// Undoes the early scope join of an admission that does not end in a saved
/// membership: it was refused, failed or timed out. Without it the mesh stays
/// listed as joined, and its inviter stays a reconnect target, until the
/// agent restarts. Admissions run in a task of their own
/// ([`admit_via_invite_on_runtime`]), so a guard is never dropped while a
/// save is still in flight.
struct ScopeJoinGuard {
    mesh: Option<crate::agent::remote::MeshHandle>,
    mesh_id: String,
}

impl ScopeJoinGuard {
    fn arm(mesh: &crate::agent::remote::MeshHandle, mesh_id: &str) -> Self {
        Self {
            mesh: Some(mesh.clone()),
            mesh_id: mesh_id.to_string(),
        }
    }

    /// The membership is saved: keep the scope.
    fn disarm(mut self) {
        self.mesh = None;
    }
}

impl Drop for ScopeJoinGuard {
    fn drop(&mut self) {
        if let Some(mesh) = self.mesh.take() {
            log::info!(
                "mesh join of '{}' did not complete; dropping its scope",
                self.mesh_id
            );
            mesh.abort_iroh_scope_join(&self.mesh_id);
        }
    }
}

async fn save_admission(save: AdmissionSave) -> Result<(), AdmissionError> {
    settle_admission_save(save.await)
}

/// Admit this node to the mesh of `invite` and save the membership.
///
/// The admission runs to its end in a task of its own, whether or not the
/// caller keeps waiting: one task owns the scope joined early, the guard
/// that undoes it and the save, so the scope stays exactly when the
/// membership was saved.
pub(crate) async fn admit_via_invite_on_runtime(
    mesh: &crate::agent::remote::MeshHandle,
    invite: &crate::agent::remote::invite::SignedInviteGrant,
) -> Result<()> {
    let (mesh, invite) = (mesh.clone(), invite.clone());
    tokio::spawn(async move { admit(&mesh, &invite).await })
        .await
        .map_err(|e| anyhow!("the mesh admission stopped: {e}"))?
}

async fn admit(
    mesh: &crate::agent::remote::MeshHandle,
    invite: &crate::agent::remote::invite::SignedInviteGrant,
) -> Result<()> {
    use crate::agent::remote::node_manager::{AdmissionRequest, AdmissionResponse};

    // Keep the typed error so callers can tell revoked from expired.
    invite.verify().map_err(anyhow::Error::from)?;
    let mesh_id = crate::agent::remote::invite::mesh_id_for(
        &invite.grant.inviter_peer_id,
        invite.grant.mesh_name.as_deref(),
    );

    let mesh_state = mesh
        .mesh_state_store()
        .cloned()
        .ok_or_else(|| anyhow!("mesh state store unavailable"))?;

    // A mesh this node is already an active member of keeps its scope when
    // this admission fails; only a scope this attempt added is undone.
    let was_member = mesh_state
        .read()
        .get(&mesh_id)
        .is_some_and(|entry| entry.status == crate::agent::remote::mesh_state::MeshStatus::Active);
    let (existing_token, fallback_peers) = match mesh_state.read().get(&mesh_id) {
        Some(entry)
            if entry.status == crate::agent::remote::mesh_state::MeshStatus::Active
                && entry
                    .membership_token
                    .as_ref()
                    .is_some_and(|token| !token.is_expired()) =>
        {
            (
                entry.membership_token.clone(),
                entry.known_peers.values().cloned().collect(),
            )
        }
        _ => (None, vec![]),
    };

    let request = match existing_token {
        Some(token) => AdmissionRequest::Token {
            membership_token: token,
            peer_id: mesh.peer_id().to_string(),
        },
        None => AdmissionRequest::Invite {
            invite_id: invite.grant.invite_id.clone(),
            mesh_name: invite.grant.mesh_name.clone(),
            peer_id: mesh.peer_id().to_string(),
        },
    };

    let admission_scope = MeshScopeId::Iroh {
        mesh_id: mesh_id.clone(),
    };

    // The inviter accepted an earlier attempt whose save failed: save that
    // membership now, without asking the inviter again (a second request
    // would spend another use of the invite, or be refused when it is used
    // up).
    if let Some(pending) = pending_admission(&mesh_state, &mesh_id, mesh) {
        let peers = peer_ids_from_strings(
            &pending
                .known_peers
                .iter()
                .map(|peer| peer.peer_id.clone())
                .collect::<Vec<_>>(),
        );
        let guard = (!was_member).then(|| ScopeJoinGuard::arm(mesh, &mesh_id));
        mesh.join_iroh_scope(&mesh_id, peers);
        let save = crate::agent::remote::admission::spawn_persist_admission(
            mesh_state.clone(),
            mesh_id.clone(),
            pending.name,
            Some(pending.token),
            pending.known_peers,
        );
        save_admission(save).await?;
        if let Some(guard) = guard {
            guard.disarm();
        }
        return Ok(());
    }

    // Join the target scope early so admission requests can reuse any peers we
    // already know about for the mesh, even before membership is confirmed.
    // The guard takes it back if admission does not end in a saved membership.
    let guard = (!was_member).then(|| ScopeJoinGuard::arm(mesh, &mesh_id));
    mesh.join_iroh_scope(
        &mesh_id,
        crate::agent::remote::admission::admission_candidates(
            &invite.grant.inviter_peer_id,
            &fallback_peers,
        )
        .map(|candidates| {
            candidates
                .into_iter()
                .map(|candidate| candidate.peer_id)
                .collect()
        })
        .unwrap_or_default(),
    );

    let response = crate::agent::remote::admission::AdmissionService::new(
        crate::agent::remote::admission::MeshAdmissionTransport::new(mesh.clone()),
        crate::agent::remote::admission::AdmissionPolicy::production(),
    )
    .admit(
        &mesh_id,
        admission_scope,
        &invite.grant.inviter_peer_id,
        &fallback_peers,
        request.clone(),
    )
    .await?;

    match response {
        AdmissionResponse::Admitted {
            membership_token,
            existing_peers,
        } => {
            let known_peers = known_peers_from_strings(
                mesh,
                &mesh_id,
                &invite.grant.inviter_peer_id,
                &existing_peers,
            );
            let admitted_peer_ids = peer_ids_from_strings(&existing_peers);
            let save = crate::agent::remote::admission::spawn_persist_admission(
                mesh_state.clone(),
                mesh_id.clone(),
                invite.grant.mesh_name.clone(),
                Some(membership_token),
                known_peers,
            );
            save_admission(save).await?;
            mesh.join_iroh_scope(&mesh_id, admitted_peer_ids);
        }
        AdmissionResponse::Readmitted { existing_peers } => {
            let known_peers = known_peers_from_strings(
                mesh,
                &mesh_id,
                &invite.grant.inviter_peer_id,
                &existing_peers,
            );
            let admitted_peer_ids = peer_ids_from_strings(&existing_peers);
            let save = crate::agent::remote::admission::spawn_persist_admission(
                mesh_state.clone(),
                mesh_id.clone(),
                invite.grant.mesh_name.clone(),
                None,
                known_peers,
            );
            save_admission(save).await?;
            mesh.join_iroh_scope(&mesh_id, admitted_peer_ids);
        }
        AdmissionResponse::Rejected { reason } => {
            return Err(anyhow!("admission rejected: {reason}"));
        }
    }

    // Membership is saved; `join_iroh_scope` above already registered the scope.
    if let Some(guard) = guard {
        guard.disarm();
    }
    Ok(())
}

/// The accepted admission to `mesh_id` kept after its save failed, when it
/// is still usable: issued to this node and not expired (an expired one is
/// dropped, and the invite is asked again).
fn pending_admission(
    mesh_state: &std::sync::Arc<parking_lot::RwLock<querymt_remote::MeshStateStore>>,
    mesh_id: &str,
    mesh: &crate::agent::remote::MeshHandle,
) -> Option<querymt_remote::PendingAdmission> {
    let local = mesh.peer_id().to_string();
    let pending = mesh_state.read().pending_admission(mesh_id).cloned()?;
    if pending.token.peer_id == local && !pending.token.is_expired() {
        return Some(pending);
    }
    mesh_state.write().discard_pending_admission(mesh_id);
    None
}

fn peer_ids_from_strings(existing_peers: &[String]) -> Vec<libp2p::PeerId> {
    existing_peers
        .iter()
        .filter_map(|peer_str| peer_str.parse().ok())
        .collect()
}

/// Dial the peers the inviter named and return them, with the inviter, as
/// the mesh's known peers. Only those: every other routed peer (LAN, other
/// meshes) belongs to no membership of this mesh, and saving it here would
/// make a leave treat it as a peer of this mesh (and forget its sharing).
fn known_peers_from_strings(
    mesh: &crate::agent::remote::MeshHandle,
    mesh_id: &str,
    inviter_peer_id: &str,
    existing_peers: &[String],
) -> Vec<crate::agent::remote::invite::PeerEntry> {
    let local = mesh.peer_id().to_string();
    let mut peers: Vec<crate::agent::remote::invite::PeerEntry> = Vec::new();
    for peer_str in
        std::iter::once(inviter_peer_id).chain(existing_peers.iter().map(String::as_str))
    {
        if peer_str == local || peers.iter().any(|p| p.peer_id == peer_str) {
            continue;
        }
        // The inviter is already being dialed for the admission itself.
        if peer_str != inviter_peer_id
            && let Ok(pid) = peer_str.parse()
        {
            mesh.dial_existing_iroh_peer(
                &pid,
                MeshScopeId::Iroh {
                    mesh_id: mesh_id.to_string(),
                },
            );
        }
        peers.push(crate::agent::remote::invite::PeerEntry {
            peer_id: peer_str.to_string(),
            addrs: vec![format!("/p2p/{peer_str}")],
        });
    }
    peers
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::remote::test_helpers::fixtures::{AgentConfigFixture, get_test_mesh};
    use kameo::actor::Spawn;
    use std::sync::Arc;

    #[tokio::test]
    async fn admission_on_custom_runtime_preserves_selected_store_and_reuses_token() {
        use crate::agent::remote::{RemoteNodeManager, scope::scoped_node_manager_for_peer};
        let mesh = get_test_mesh().await.clone();
        let config = AgentConfigFixture::new().await;
        let registry = Arc::new(tokio::sync::Mutex::new(
            crate::agent::session_registry::SessionRegistry::new(config.config.clone()),
        ));
        let actor = RemoteNodeManager::spawn(RemoteNodeManager::new(
            config.config.clone(),
            registry.clone(),
            std::sync::Arc::new(crate::agent::SessionMaterializer::new(
                config.config.clone(),
            )),
            Some(mesh.clone()),
            None,
        ));
        crate::agent::remote::test_helpers::fixtures::route_node_manager(&mesh, &actor);
        let name = format!("selected-store-{}", uuid::Uuid::now_v7());
        let invite = mesh
            .create_invite(Some(name), None, Some(1), false)
            .unwrap();
        let mesh_id = crate::agent::remote::invite::mesh_id_for(
            &invite.grant.inviter_peer_id,
            invite.grant.mesh_name.as_deref(),
        );
        let selected_store = mesh.mesh_state_store().unwrap().clone();
        let preserved = format!("preserved-{}", uuid::Uuid::now_v7());
        selected_store
            .write()
            .upsert_hosted_mesh(preserved.clone(), None, None)
            .unwrap();
        let actor_name = scoped_node_manager_for_peer(
            &MeshScopeId::Iroh {
                mesh_id: mesh_id.clone(),
            },
            &mesh.peer_id().to_string(),
        );
        mesh.register_actor(actor.clone(), actor_name.clone()).await;
        // A machine this node reaches on the LAN, in no membership of the mesh.
        let lan_peer = libp2p::PeerId::random();
        mesh.inject_known_peer_for_test(lan_peer);
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            admit_via_invite_on_runtime(&mesh, &invite),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            selected_store.read().get(&preserved).is_some(),
            "admission must not replace the selected store with the default file"
        );
        assert!(
            !selected_store
                .read()
                .mesh_peer_ids(&mesh_id)
                .contains(&lan_peer.to_string()),
            "a routed peer outside the mesh is not saved as its peer"
        );
        assert!(
            selected_store
                .read()
                .get(&mesh_id)
                .unwrap()
                .membership_token
                .is_some()
        );
        // The single-use invite is consumed. A second admission must load the
        // saved token from the same identity-selected store, not consume it again.
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            admit_via_invite_on_runtime(&mesh, &invite),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(selected_store.read().get(&preserved).is_some());
        mesh.deregister_actor(&actor_name);
    }

    #[tokio::test]
    async fn a_refused_invite_leaves_no_scope_behind() {
        use crate::agent::remote::{RemoteNodeManager, scope::scoped_node_manager_for_peer};
        let mesh = get_test_mesh().await.clone();
        let config = AgentConfigFixture::new().await;
        let registry = Arc::new(tokio::sync::Mutex::new(
            crate::agent::session_registry::SessionRegistry::new(config.config.clone()),
        ));
        let actor = RemoteNodeManager::spawn(RemoteNodeManager::new(
            config.config.clone(),
            registry.clone(),
            std::sync::Arc::new(crate::agent::SessionMaterializer::new(
                config.config.clone(),
            )),
            Some(mesh.clone()),
            None,
        ));
        crate::agent::remote::test_helpers::fixtures::route_node_manager(&mesh, &actor);
        let name = format!("refused-{}", uuid::Uuid::now_v7());
        let invite = mesh
            .create_invite(Some(name), None, Some(1), false)
            .unwrap();
        let mesh_id = crate::agent::remote::invite::mesh_id_for(
            &invite.grant.inviter_peer_id,
            invite.grant.mesh_name.as_deref(),
        );
        let scope = MeshScopeId::Iroh {
            mesh_id: mesh_id.clone(),
        };
        // This node holds no saved membership of the mesh: it is only trying to
        // join it. The inviter then refuses the (revoked) invite.
        mesh.mesh_state_store()
            .unwrap()
            .write()
            .mark_left(&mesh_id)
            .unwrap();
        mesh.invite_store()
            .unwrap()
            .write()
            .revoke(&invite.grant.invite_id)
            .unwrap();
        let actor_name = scoped_node_manager_for_peer(&scope, &mesh.peer_id().to_string());
        mesh.register_actor(actor.clone(), actor_name.clone()).await;

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            admit_via_invite_on_runtime(&mesh, &invite),
        )
        .await
        .unwrap();
        mesh.deregister_actor(&actor_name);

        assert!(result.is_err(), "a revoked invite is refused");
        assert!(
            !mesh.has_unsaved_iroh_scope(&mesh_id),
            "the refused join must not leave the mesh behind in memory"
        );
        assert!(!mesh.active_scopes().contains(&scope));
        assert!(!mesh.joined_iroh_scopes().contains(&scope));
    }
}
