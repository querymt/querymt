use crate::agent::remote::mesh::{MeshError, MeshScopeId};
use querymt_remote::{IrohMeshConfig, MeshRuntimeConfig, MeshRuntimeHandle};
use std::path::PathBuf;

/// Join an existing mesh using a signed invite grant.
///
/// Steps:
/// 1. Verify the invite grant signature and check expiry.
/// 2. Bootstrap the iroh swarm with the selected identity and dial the inviter.
/// 3. Check that identity's mesh state for an existing token and fallback peers.
///    If found, use `AdmissionRequest::Token`; otherwise use
///    `AdmissionRequest::Invite` (first join, consumes one invite use).
/// 4. Send the admission request to the target peer's `RemoteNodeManager`.
/// 5. On `Admitted` - persist the returned `MembershipToken` and known peers.
/// 6. On `Rejected` - disconnect and return an error.
///
/// After this call the local node is a full mesh member and can discover other
/// members via Kademlia / iroh relay.
///
/// # Arguments
/// - `invite` - a decoded `SignedInviteGrant` (signature verified offline)
/// - `identity_file` - optional path to the persistent ed25519 identity file
/// - `iroh_gso` - whether to enable GSO on the actor endpoint
pub async fn join_mesh_via_invite(
    invite: &crate::agent::remote::invite::SignedInviteGrant,
    identity_file: Option<PathBuf>,
    iroh_gso: bool,
    iroh_dns: Option<querymt_remote::IrohDnsConfig>,
) -> Result<MeshRuntimeHandle, MeshError> {
    use crate::agent::remote::invite::mesh_id_for;

    invite
        .verify()
        .map_err(|e| MeshError::SwarmError(e.to_string()))?;

    let mesh_id = mesh_id_for(
        &invite.grant.inviter_peer_id,
        invite.grant.mesh_name.as_deref(),
    );

    let config = MeshRuntimeConfig {
        enabled: true,
        lan: None,
        iroh_enabled: true,
        iroh_gso,
        iroh_dns,
        iroh_scopes: vec![IrohMeshConfig {
            mesh_id: mesh_id.clone(),
            invite: Some(invite.encode()),
            name: invite.grant.mesh_name.clone(),
        }],
        identity_file,
        request_timeout: std::time::Duration::from_secs(300),
        stream_reconnect_grace: std::time::Duration::from_secs(120),
        node_name: None,
        peers: Vec::new(),
        auto_fallback: false,
        access: Default::default(),
    };
    let runtime = querymt_remote::bootstrap_mesh_runtime(&config).await?;
    if let Err(error) = admit_into_runtime(&runtime, invite, &mesh_id).await {
        // Nothing keeps this runtime on failure: stop it, so it does not go on
        // dialing the inviter or holding the identity.
        runtime.shutdown().await;
        return Err(error);
    }
    Ok(runtime)
}

/// Send the admission request of `invite` through `runtime` and save the
/// membership it brings: the same admission a running agent does
/// ([`crate::api::mesh::admit_via_invite_on_runtime`]), then announce the scope.
async fn admit_into_runtime(
    runtime: &MeshRuntimeHandle,
    invite: &crate::agent::remote::invite::SignedInviteGrant,
    mesh_id: &str,
) -> Result<(), MeshError> {
    log::info!(
        "Joining mesh via invite (inviter={}, name={:?})",
        invite.grant.inviter_peer_id,
        invite.grant.mesh_name
    );
    let mut mesh = runtime.as_mesh_handle().clone();
    crate::api::mesh::admit_via_invite_on_runtime(&mut mesh, invite)
        .await
        .map_err(|e| MeshError::SwarmError(e.to_string()))?;
    mesh.emit_scope_joined(MeshScopeId::Iroh {
        mesh_id: mesh_id.to_string(),
    });
    Ok(())
}
