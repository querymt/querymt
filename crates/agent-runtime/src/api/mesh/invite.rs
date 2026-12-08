//! Invite admission flow for attaching a running mesh handle to a remote mesh.

use anyhow::{Result, anyhow};

use crate::agent::remote::MeshScopeId;

/// Undoes the early scope join of an admission that does not end in a saved
/// membership: it was refused, failed, timed out, or its task was dropped.
/// Without it the mesh stays listed as joined, and its inviter stays a
/// reconnect target, until the agent restarts.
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

pub(crate) async fn admit_via_invite_on_runtime(
    mesh: &mut crate::agent::remote::MeshHandle,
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
            let known_peers = known_peers_from_strings(mesh, &mesh_id, &existing_peers);
            let admitted_peer_ids = peer_ids_from_strings(&existing_peers);
            crate::agent::remote::admission::persist_admission(
                mesh_state.clone(),
                mesh_id.clone(),
                invite.grant.mesh_name.clone(),
                Some(membership_token),
                known_peers,
            )
            .await?;
            mesh.join_iroh_scope(&mesh_id, admitted_peer_ids);
        }
        AdmissionResponse::Readmitted { existing_peers } => {
            let known_peers = known_peers_from_strings(mesh, &mesh_id, &existing_peers);
            let admitted_peer_ids = peer_ids_from_strings(&existing_peers);
            crate::agent::remote::admission::persist_admission(
                mesh_state.clone(),
                mesh_id.clone(),
                invite.grant.mesh_name.clone(),
                None,
                known_peers,
            )
            .await?;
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

fn peer_ids_from_strings(existing_peers: &[String]) -> Vec<libp2p::PeerId> {
    existing_peers
        .iter()
        .filter_map(|peer_str| peer_str.parse().ok())
        .collect()
}

fn known_peers_from_strings(
    mesh: &crate::agent::remote::MeshHandle,
    mesh_id: &str,
    existing_peers: &[String],
) -> Vec<crate::agent::remote::invite::PeerEntry> {
    let mut all_peer_strs: Vec<String> = mesh
        .known_peer_ids()
        .into_iter()
        .map(|pid| pid.to_string())
        .collect();
    for peer_str in existing_peers {
        if let Ok(pid) = peer_str.parse() {
            mesh.dial_existing_iroh_peer(
                &pid,
                MeshScopeId::Iroh {
                    mesh_id: mesh_id.to_string(),
                },
            );
        }
        if !all_peer_strs.contains(peer_str) {
            all_peer_strs.push(peer_str.clone());
        }
    }
    all_peer_strs
        .into_iter()
        .map(|pid| crate::agent::remote::invite::PeerEntry {
            peer_id: pid.clone(),
            addrs: vec![format!("/p2p/{pid}")],
        })
        .collect()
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
        let mut mesh = get_test_mesh().await.clone();
        let config = AgentConfigFixture::new().await;
        let registry = Arc::new(tokio::sync::Mutex::new(
            crate::agent::session_registry::SessionRegistry::new(config.config.clone()),
        ));
        let actor = RemoteNodeManager::spawn(RemoteNodeManager::new(
            config.config.clone(),
            registry,
            Some(mesh.clone()),
            Arc::new(parking_lot::Mutex::new(None)),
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
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            admit_via_invite_on_runtime(&mut mesh, &invite),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            selected_store.read().get(&preserved).is_some(),
            "admission must not replace the selected store with the default file"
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
            admit_via_invite_on_runtime(&mut mesh, &invite),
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
        let mut mesh = get_test_mesh().await.clone();
        let config = AgentConfigFixture::new().await;
        let registry = Arc::new(tokio::sync::Mutex::new(
            crate::agent::session_registry::SessionRegistry::new(config.config.clone()),
        ));
        let actor = RemoteNodeManager::spawn(RemoteNodeManager::new(
            config.config.clone(),
            registry,
            Some(mesh.clone()),
            Arc::new(parking_lot::Mutex::new(None)),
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
            admit_via_invite_on_runtime(&mut mesh, &invite),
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
