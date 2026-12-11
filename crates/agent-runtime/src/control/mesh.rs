use crate::LocalAgentHandle;
use agent_client_protocol::Error;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshScopeInfo {
    pub kind: String,
    pub id: String,
    /// This agent's part in an iroh mesh: `member` (joined, can be left with
    /// `querymt/mesh/leave`), `host` or `both`. Absent when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// The mesh's name as saved with its membership (an iroh mesh named by
    /// its invite). Absent when it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshStatusInfo {
    pub enabled: bool,
    pub peer_id: Option<String>,
    #[serde(default)]
    pub hostname: Option<String>,
    pub transport: Option<String>,
    pub known_peer_count: u32,
    pub has_invite_store: bool,
    pub has_mesh_state_store: bool,
    pub scopes: Vec<MeshScopeInfo>,
    #[serde(default)]
    pub iroh: Option<querymt_remote::IrohTransportDiagnostics>,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshJoinRequest {
    pub invite: String,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshJoinInfo {
    pub joined: bool,
    pub peer_id: String,
    pub mesh_id: String,
    pub mesh_name: Option<String>,
    pub inviter_peer_id: String,
    pub already_joined: bool,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectMeshInviteRequest {
    pub invite: String,
}

/// What an invite says, read without joining it.
#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshInviteInspectInfo {
    pub mesh_name: Option<String>,
    pub inviter_peer_id: String,
    /// Epoch seconds; 0 when the invite does not expire.
    #[typeshare(serialized_as = "number")]
    pub expires_at: u64,
    pub expired: bool,
    pub already_joined: bool,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaveMeshRequest {
    pub mesh_id: String,
    /// Also remove the saved sharing of the machines only this mesh shared
    /// (machines still reachable on the LAN or through another mesh keep
    /// theirs). Agents that advertise `features.mesh_leave_forget` honour it.
    #[serde(default)]
    pub forget_peers: bool,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshLeftInfo {
    /// Whether this call left a mesh; `false` when it did not (a retry of the
    /// forgetting may still name `forgotten_peers`). Only `true` sends
    /// `querymt/mesh/left`.
    pub left: bool,
    /// The mesh runtime did not acknowledge in time that it dropped the
    /// mesh's routes and connections: its peers may still be listed until
    /// they expire. A saved membership is left regardless; undoing a mesh held
    /// without a saved membership changes no membership.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unconfirmed: bool,
    /// Peers whose saved sharing was removed, with `forget_peers`.
    #[serde(default)]
    pub forgotten_peers: Vec<String>,
    /// Peers whose saved sharing could not be removed, with `forget_peers`.
    /// The agent retries them when it starts; leaving the same mesh again
    /// with `forget_peers` retries them at once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_peers: Vec<String>,
}

/// Why `querymt/mesh/join` failed; carried as `reason` in the error data.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeshJoinFailureReason {
    InviterUnreachable,
    InviteRevoked,
    InviteConsumed,
    InviteExpired,
    MeshNotRunning,
    Other,
}

#[cfg(feature = "remote")]
impl MeshJoinFailureReason {
    /// The reason for a failed `join_mesh_invite`, from the typed error where
    /// one exists. A rejection from the inviter travels as text (the invite
    /// error's message), so that is matched against the same messages.
    fn from_error(error: &anyhow::Error) -> Self {
        use crate::agent::remote::admission::AdmissionError;
        use crate::agent::remote::invite::InviteError;

        let from_invite = |error: &InviteError| match error {
            InviteError::InviteRevoked => Some(Self::InviteRevoked),
            InviteError::InviteConsumed => Some(Self::InviteConsumed),
            InviteError::Expired => Some(Self::InviteExpired),
            _ => None,
        };
        for cause in error.chain() {
            if let Some(reason) = cause.downcast_ref::<InviteError>().and_then(from_invite) {
                return reason;
            }
            match cause.downcast_ref::<AdmissionError>() {
                Some(AdmissionError::Rejected { reason }) => {
                    for known in [
                        InviteError::InviteRevoked,
                        InviteError::InviteConsumed,
                        InviteError::Expired,
                    ] {
                        if reason.contains(&known.to_string()) {
                            return from_invite(&known).unwrap_or(Self::Other);
                        }
                    }
                    return Self::Other;
                }
                Some(
                    AdmissionError::NoReachablePeer { .. }
                    | AdmissionError::BeforeDispatch(_)
                    | AdmissionError::Transport(_),
                ) => return Self::InviterUnreachable,
                _ => {}
            }
        }
        Self::Other
    }
}

#[cfg(feature = "remote")]
fn join_error(reason: MeshJoinFailureReason, message: impl std::fmt::Display) -> Error {
    Error::internal_error()
        .data(serde_json::json!({"error": message.to_string(), "reason": reason}))
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshNodesInfo {
    pub nodes: Vec<crate::control::remote::RemoteNodeInfo>,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateMeshInviteRequest {
    #[serde(default)]
    pub mesh_name: Option<String>,
    #[serde(default)]
    pub ttl: Option<String>,
    #[serde(default)]
    pub max_uses: Option<u32>,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshInviteCreatedInfo {
    pub invite_id: String,
    pub url: String,
    pub qr_code: Option<String>,
    #[typeshare(serialized_as = "number")]
    pub expires_at: u64,
    #[typeshare(serialized_as = "number")]
    pub max_uses: u32,
    pub mesh_name: Option<String>,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshInviteInfo {
    pub invite_id: String,
    pub mesh_name: Option<String>,
    #[typeshare(serialized_as = "number")]
    pub expires_at: u64,
    #[typeshare(serialized_as = "number")]
    pub max_uses: u32,
    #[typeshare(serialized_as = "number")]
    pub uses_remaining: u32,
    pub status: String,
    pub used_by: Vec<String>,
    #[typeshare(serialized_as = "number")]
    pub created_at: u64,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshInviteListInfo {
    pub invites: Vec<MeshInviteInfo>,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevokeMeshInviteRequest {
    pub invite_id: String,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshInviteRevokedInfo {
    pub success: bool,
    pub invite_id: String,
    pub message: Option<String>,
}

#[cfg(feature = "remote")]
fn map_invite_record(record: &crate::agent::remote::invite::InviteRecord) -> MeshInviteInfo {
    MeshInviteInfo {
        invite_id: record.invite_id.clone(),
        mesh_name: record.grant.mesh_name.clone(),
        expires_at: record.grant.expires_at,
        max_uses: record.grant.max_uses,
        uses_remaining: record.uses_remaining,
        status: match record.status {
            crate::agent::remote::invite::InviteStatus::Pending => "pending",
            crate::agent::remote::invite::InviteStatus::Consumed => "consumed",
            crate::agent::remote::invite::InviteStatus::Revoked => "revoked",
        }
        .to_string(),
        used_by: record.used_by.clone(),
        created_at: record.created_at,
    }
}

#[allow(unused_variables)] // `agent` is read with some feature sets only
pub async fn status(agent: &LocalAgentHandle) -> MeshStatusInfo {
    #[cfg(not(feature = "remote"))]
    let _ = agent;
    #[cfg(feature = "remote")]
    {
        if let Some(mesh) = agent.mesh() {
            let transport = if mesh.is_iroh_transport_internal() {
                "iroh"
            } else {
                "lan"
            };
            let runtime = crate::agent::remote::MeshRuntimeHandle::from(mesh.clone());
            let scopes = runtime
                .active_scopes()
                .into_iter()
                .map(|scope| match scope {
                    crate::agent::remote::MeshScopeId::Lan { lan_id, .. } => MeshScopeInfo {
                        kind: "lan".to_string(),
                        id: lan_id,
                        role: None,
                        name: None,
                    },
                    crate::agent::remote::MeshScopeId::Iroh { mesh_id } => {
                        let (role, name) = runtime
                            .mesh_state_store()
                            .and_then(|store| {
                                store.read().get(&mesh_id).map(|entry| {
                                    let role = match entry.role {
                                        crate::agent::remote::MeshLocalRole::Host => "host",
                                        crate::agent::remote::MeshLocalRole::Member => "member",
                                        crate::agent::remote::MeshLocalRole::Both => "both",
                                    };
                                    (Some(role.to_string()), entry.name.clone())
                                })
                            })
                            .unwrap_or_default();
                        // A membership saved without its name (by an older
                        // version, or kept by a readmission) is named by its
                        // ID, which carries the invite's mesh name.
                        let name = name.or_else(|| {
                            querymt_remote::invite::mesh_name_from_id(&mesh_id).map(str::to_owned)
                        });
                        MeshScopeInfo {
                            kind: "iroh".to_string(),
                            id: mesh_id,
                            role,
                            name,
                        }
                    }
                })
                .collect();
            return MeshStatusInfo {
                enabled: true,
                peer_id: Some(mesh.peer_id().to_string()),
                hostname: Some(mesh.local_hostname().to_string()),
                transport: Some(transport.to_string()),
                known_peer_count: crate::agent::utils::u32_from_usize(
                    mesh.known_peer_ids().len(),
                    "known_peer_count",
                    None,
                ),
                has_invite_store: mesh.invite_store().is_some(),
                has_mesh_state_store: mesh.mesh_state_store().is_some(),
                scopes,
                iroh: runtime.iroh_diagnostics(),
            };
        }
    }

    MeshStatusInfo {
        enabled: false,
        peer_id: None,
        hostname: None,
        transport: None,
        known_peer_count: 0,
        has_invite_store: false,
        has_mesh_state_store: false,
        scopes: Vec::new(),
        iroh: None,
    }
}

pub async fn join(
    agent: &LocalAgentHandle,
    request: MeshJoinRequest,
) -> Result<MeshJoinInfo, Error> {
    #[cfg(feature = "remote")]
    {
        let invite = crate::agent::remote::invite::SignedInviteGrant::decode(request.invite.trim())
            .map_err(|e| {
                Error::invalid_params().data(serde_json::json!({
                    "error": format!("invalid mesh invite: {}", e),
                    "reason": MeshJoinFailureReason::Other,
                }))
            })?;

        let mesh = agent.mesh().ok_or_else(|| {
            join_error(
                MeshJoinFailureReason::MeshNotRunning,
                "mesh not running: start the agent with mesh enabled",
            )
        })?;
        // The join decides `already_joined` under its per-mesh gate: a
        // check made here could race a join still in flight.
        let outcome = agent
            .join_mesh_invite(invite)
            .await
            .map_err(|e| join_error(MeshJoinFailureReason::from_error(&e), format!("{e:#}")))?;

        let response = MeshJoinInfo {
            joined: true,
            peer_id: mesh.peer_id().to_string(),
            mesh_id: outcome.mesh_id,
            mesh_name: outcome.mesh_name,
            inviter_peer_id: outcome.inviter_peer_id,
            already_joined: outcome.already_joined,
        };
        if response.already_joined {
            // Nothing changed, so there is nothing to announce.
            return Ok(response);
        }
        // Every client, the stdio one too, as a leave is announced.
        agent
            .notify_all_clients(
                crate::acp::shared::QMT_NOTIFICATION_MESH_JOINED,
                &crate::control::notifications::MeshJoinedNotification {
                    peer_id: response.peer_id.clone(),
                    transport: "iroh".to_string(),
                },
            )
            .await;
        Ok(response)
    }

    #[cfg(not(feature = "remote"))]
    {
        let _ = agent;
        let _ = request;
        Err(Error::method_not_found())
    }
}

/// Read what an invite says without acting on it: no dial, no use consumed, no
/// membership change, and no running mesh needed.
pub async fn inspect_invite(
    agent: &LocalAgentHandle,
    request: InspectMeshInviteRequest,
) -> Result<MeshInviteInspectInfo, Error> {
    #[cfg(feature = "remote")]
    {
        let invalid = |e: crate::agent::remote::invite::InviteError| {
            Error::invalid_params().data(serde_json::json!({
                "error": format!("invalid mesh invite: {e}"),
                "reason": "invalid_invite",
            }))
        };
        let invite = crate::agent::remote::invite::SignedInviteGrant::decode(request.invite.trim())
            .map_err(invalid)?;
        // Signature only: an expired invite is reported, not refused.
        invite.verify_signature().map_err(invalid)?;

        let mesh_id = crate::agent::remote::invite::mesh_id_for(
            &invite.grant.inviter_peer_id,
            invite.grant.mesh_name.as_deref(),
        );
        let joined = match agent.joined_mesh_ids() {
            Some(joined) => joined,
            // Mesh off: read the saved membership of the configured identity
            // (the file a mesh start would open) without opening, and so
            // creating or migrating, it.
            None => agent
                .configured_mesh_state_path()
                .and_then(|path| {
                    Ok(crate::agent::remote::MeshStateStore::peek_active_mesh_ids(
                        &path,
                    )?)
                })
                .unwrap_or_else(|error| {
                    log::warn!("cannot read mesh membership for invite preview: {error}");
                    Vec::new()
                }),
        };
        Ok(MeshInviteInspectInfo {
            mesh_name: invite.grant.mesh_name.clone(),
            inviter_peer_id: invite.grant.inviter_peer_id.clone(),
            expires_at: invite.grant.expires_at,
            expired: invite.grant.is_expired(),
            already_joined: joined.contains(&mesh_id),
        })
    }

    #[cfg(not(feature = "remote"))]
    {
        let _ = agent;
        let _ = request;
        Err(Error::method_not_found())
    }
}

/// Stop this agent's membership in a joined mesh, then tell every client
/// (`querymt/mesh/left`, the counterpart of `querymt/mesh/joined`).
pub async fn leave(
    agent: &LocalAgentHandle,
    request: LeaveMeshRequest,
) -> Result<MeshLeftInfo, Error> {
    #[cfg(feature = "remote")]
    {
        let outcome = agent
            .leave_mesh_scope(&request.mesh_id, request.forget_peers)
            .await
            .map_err(|e| {
                Error::internal_error().data(serde_json::json!({"error": format!("{e:#}")}))
            })?;
        if outcome.left {
            let peer_id = agent
                .mesh()
                .map(|mesh| mesh.peer_id().to_string())
                .unwrap_or_default();
            agent
                .notify_all_clients(
                    crate::acp::shared::QMT_NOTIFICATION_MESH_LEFT,
                    &crate::control::notifications::MeshLeftNotification {
                        peer_id,
                        mesh_id: request.mesh_id.clone(),
                    },
                )
                .await;
        }
        Ok(MeshLeftInfo {
            left: outcome.left,
            unconfirmed: outcome.unconfirmed,
            forgotten_peers: outcome.forgotten_peers,
            failed_peers: outcome.failed_peers,
        })
    }

    #[cfg(not(feature = "remote"))]
    {
        let _ = agent;
        let _ = request;
        Err(Error::method_not_found())
    }
}

pub async fn list_nodes(agent: &LocalAgentHandle) -> MeshNodesInfo {
    MeshNodesInfo {
        nodes: crate::control::remote::list_remote_nodes(agent).await,
    }
}

pub async fn create_invite(
    agent: &LocalAgentHandle,
    request: CreateMeshInviteRequest,
) -> Result<MeshInviteCreatedInfo, Error> {
    #[cfg(feature = "remote")]
    {
        let Some(mesh) = agent.mesh() else {
            return Err(Error::invalid_request()
                .data(serde_json::json!({"error": "mesh not bootstrapped - start with --mesh"})));
        };

        if !mesh.is_iroh_transport_internal() {
            return Err(Error::invalid_request().data(serde_json::json!({
                "error": "mesh invites require iroh transport; restart host with --mesh --mesh-invite (or set transport=iroh)"
            })));
        }

        let ttl_secs = request
            .ttl
            .as_deref()
            .and_then(crate::agent::remote::invite::parse_duration_secs)
            .or(Some(24 * 3600));

        let invite = mesh
            .create_invite(request.mesh_name.clone(), ttl_secs, request.max_uses, false)
            .map_err(|e| {
                Error::internal_error().data(serde_json::json!({"error": format!("{e}")}))
            })?;
        let scope = crate::agent::remote::scope::MeshScopeId::Iroh {
            mesh_id: crate::agent::remote::invite::mesh_id_for(
                &invite.grant.inviter_peer_id,
                invite.grant.mesh_name.as_deref(),
            ),
        };
        agent
            .publish_mesh_scope(
                &crate::agent::remote::MeshRuntimeHandle::from(mesh.clone()),
                &scope,
            )
            .await
            .map_err(|e| {
                Error::internal_error().data(serde_json::json!({"error": format!("{e}")}))
            })?;

        let url = invite.to_url();
        let qr_code = crate::agent::remote::qr::render_to_terminal(&url);

        Ok(MeshInviteCreatedInfo {
            invite_id: invite.grant.invite_id,
            url,
            qr_code,
            expires_at: invite.grant.expires_at,
            max_uses: invite.grant.max_uses,
            mesh_name: request.mesh_name,
        })
    }

    #[cfg(not(feature = "remote"))]
    {
        let _ = agent;
        let _ = request;
        Err(Error::method_not_found())
    }
}

pub async fn list_invites(agent: &LocalAgentHandle) -> Result<MeshInviteListInfo, Error> {
    #[cfg(feature = "remote")]
    {
        let Some(mesh) = agent.mesh() else {
            return Ok(MeshInviteListInfo {
                invites: Vec::new(),
            });
        };
        let invites = if let Some(store) = mesh.invite_store() {
            store
                .read()
                .list_pending()
                .into_iter()
                .map(map_invite_record)
                .collect()
        } else {
            Vec::new()
        };
        Ok(MeshInviteListInfo { invites })
    }

    #[cfg(not(feature = "remote"))]
    {
        let _ = agent;
        Err(Error::method_not_found())
    }
}

pub async fn revoke_invite(
    agent: &LocalAgentHandle,
    request: RevokeMeshInviteRequest,
) -> Result<MeshInviteRevokedInfo, Error> {
    #[cfg(feature = "remote")]
    {
        let Some(mesh) = agent.mesh() else {
            return Ok(MeshInviteRevokedInfo {
                success: false,
                invite_id: request.invite_id,
                message: Some("mesh not bootstrapped - start with --mesh".to_string()),
            });
        };

        let result = if let Some(store) = mesh.invite_store() {
            store.write().revoke(&request.invite_id)
        } else {
            Err(crate::agent::remote::invite::InviteError::StoreError(
                "invite store not available".to_string(),
            ))
        };

        match result {
            Ok(()) => Ok(MeshInviteRevokedInfo {
                success: true,
                invite_id: request.invite_id,
                message: None,
            }),
            Err(e) => Ok(MeshInviteRevokedInfo {
                success: false,
                invite_id: request.invite_id,
                message: Some(e.to_string()),
            }),
        }
    }

    #[cfg(not(feature = "remote"))]
    {
        let _ = agent;
        let _ = request;
        Err(Error::method_not_found())
    }
}

#[cfg(all(test, feature = "remote"))]
mod tests {
    use super::*;
    use crate::model_inventory::catalog_fixture::CatalogFixture;
    use querymt_remote::invite::{InviteError, InviteGrant, InviteStore, SignedInviteGrant};
    use querymt_remote::{
        LanDiscovery, LanMeshConfig, MeshAccessStore, MeshRuntimeConfig, MeshStateStore,
    };
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    fn key() -> libp2p::identity::Keypair {
        libp2p::identity::Keypair::generate_ed25519()
    }

    fn invite_named(key: &libp2p::identity::Keypair, name: &str) -> SignedInviteGrant {
        let dir = tempfile::tempdir().unwrap();
        InviteStore::load_or_create(&dir.path().join("invites.json"))
            .unwrap()
            .create_invite(
                key,
                &key.public().to_peer_id().to_string(),
                Some(name.to_string()),
                Some(3600),
                1,
                Default::default(),
            )
            .unwrap()
    }

    fn mesh_id_of(invite: &SignedInviteGrant) -> String {
        querymt_remote::invite::mesh_id_for(
            &invite.grant.inviter_peer_id,
            invite.grant.mesh_name.as_deref(),
        )
    }

    /// Record membership of `mesh_id` the way a completed join does.
    fn save_joined(path: &Path, mesh_id: &str) {
        let store = MeshStateStore::shared(path).unwrap();
        let token = querymt_remote::invite::MembershipToken::issue(
            mesh_id.to_string(),
            "joiner",
            &key(),
            "invite".to_string(),
            Default::default(),
            0,
        )
        .unwrap();
        // A join keeps the invite's mesh name, the part after the inviter.
        let name = mesh_id.split_once(':').map(|(_, name)| name.to_string());
        store
            .write()
            .upsert_joined_mesh(token, name, vec![])
            .unwrap();
    }

    /// An agent with mesh off whose saved state lives in a private config dir.
    fn config_dir_for_mesh_off(dir: &Path) -> PathBuf {
        // SAFETY: nextest runs each test in its own process.
        unsafe { std::env::set_var("QMT_CONFIG_DIR", dir) };
        crate::agent::remote::mesh_state::default_mesh_state_path().unwrap()
    }

    /// An agent with mesh on, already a member of `joined` and host of `hosted`.
    async fn agent_with_mesh(
        dir: &Path,
        joined: &[&str],
        hosted: &[&str],
    ) -> (LocalAgentHandle, PathBuf) {
        let (config, _fixture, _config_dir) = CatalogFixture::config().await;
        let agent = LocalAgentHandle::from_config(config);
        let state_path = dir.join("identity.key.mesh_state.json");
        let store = MeshStateStore::shared(&state_path).unwrap();
        for id in joined {
            save_joined(&state_path, id);
        }
        for id in hosted {
            store
                .write()
                .upsert_hosted_mesh((*id).to_string(), None, None)
                .unwrap();
        }
        let deadline = Duration::from_secs(5);
        let runtime = querymt_remote::bootstrap_mesh_runtime_with_policy(
            &MeshRuntimeConfig {
                enabled: true,
                lan: Some(LanMeshConfig {
                    listen: Some("/ip4/127.0.0.1/tcp/0".into()),
                    discovery: LanDiscovery::None,
                    directory: querymt_remote::DirectoryMode::Cached,
                }),
                // Membership is only loaded when iroh is on.
                iroh_enabled: true,
                iroh_gso: false,
                iroh_dns: None,
                iroh_scopes: vec![],
                identity_file: Some(dir.join("identity.key")),
                request_timeout: deadline,
                stream_reconnect_grace: deadline,
                node_name: None,
                peers: vec![],
                auto_fallback: false,
                access: Default::default(),
            },
            std::sync::Arc::new(MeshAccessStore::new(store)),
        )
        .await
        .unwrap();
        agent.set_mesh(runtime.as_mesh_handle().clone());
        (agent, state_path)
    }

    async fn inspect(
        agent: &LocalAgentHandle,
        invite: &SignedInviteGrant,
    ) -> MeshInviteInspectInfo {
        inspect_invite(
            agent,
            InspectMeshInviteRequest {
                invite: invite.to_url(),
            },
        )
        .await
        .unwrap()
    }

    fn reason_of(error: &Error) -> serde_json::Value {
        error.data.clone().unwrap()["reason"].clone()
    }

    async fn mesh_off_agent() -> LocalAgentHandle {
        let (config, _fixture, dir) = CatalogFixture::config().await;
        std::mem::forget(dir);
        LocalAgentHandle::from_config(config)
    }

    #[tokio::test]
    async fn preview_with_mesh_off() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = config_dir_for_mesh_off(dir.path());
        save_joined(&state_path, "someone:else");
        let before = std::fs::read(&state_path).unwrap();
        let agent = mesh_off_agent().await;
        let invite = invite_named(&key(), "studio");

        let info = inspect(&agent, &invite).await;
        assert_eq!(info.mesh_name.as_deref(), Some("studio"));
        assert_eq!(info.inviter_peer_id, invite.grant.inviter_peer_id);
        assert_eq!(info.expires_at, invite.grant.expires_at);
        assert!(!info.expired);
        assert!(!info.already_joined);
        assert!(agent.mesh().is_none());
        assert_eq!(std::fs::read(&state_path).unwrap(), before);

        // The bare token works too, and the wire names are the ones clients read.
        let value = serde_json::to_value(&info).unwrap();
        for field in [
            "mesh_name",
            "inviter_peer_id",
            "expires_at",
            "expired",
            "already_joined",
        ] {
            assert!(value.get(field).is_some(), "missing {field}");
        }
    }

    #[tokio::test]
    async fn inspect_reports_already_joined() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = config_dir_for_mesh_off(dir.path());
        let invite = invite_named(&key(), "studio");
        save_joined(&state_path, &mesh_id_of(&invite));
        let before = std::fs::read(&state_path).unwrap();
        let agent = mesh_off_agent().await;

        assert!(inspect(&agent, &invite).await.already_joined);
        assert_eq!(std::fs::read(&state_path).unwrap(), before);
    }

    #[tokio::test]
    async fn an_expired_invite_is_reported_not_rejected() {
        let dir = tempfile::tempdir().unwrap();
        config_dir_for_mesh_off(dir.path());
        let agent = mesh_off_agent().await;
        let key = key();
        let expired = InviteGrant {
            version: 3,
            invite_id: uuid::Uuid::now_v7().to_string(),
            inviter_peer_id: key.public().to_peer_id().to_string(),
            mesh_name: Some("old".into()),
            expires_at: 1,
            max_uses: 1,
            permissions: Default::default(),
        }
        .sign(&key)
        .unwrap();

        let info = inspect(&agent, &expired).await;
        assert!(info.expired);
        assert_eq!(info.expires_at, 1);
    }

    #[tokio::test]
    async fn a_malformed_or_forged_invite_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = config_dir_for_mesh_off(dir.path());
        let agent = mesh_off_agent().await;

        let mut forged = invite_named(&key(), "studio");
        forged.grant.mesh_name = Some("other".into());
        for text in ["not an invite".to_string(), forged.to_url()] {
            let error = inspect_invite(&agent, InspectMeshInviteRequest { invite: text })
                .await
                .unwrap_err();
            assert_eq!(error.code, Error::invalid_params().code);
            assert_eq!(reason_of(&error), "invalid_invite");
            assert!(error.data.unwrap()["error"].is_string());
        }
        assert!(!state_path.exists());
    }

    #[test]
    fn join_failures_are_classified_from_the_typed_error() {
        use crate::agent::remote::admission::AdmissionError;
        let rejected = |e: InviteError| {
            anyhow::Error::from(AdmissionError::Rejected {
                reason: e.to_string(),
            })
        };
        let reason = |e: &anyhow::Error| MeshJoinFailureReason::from_error(e);
        assert_eq!(
            reason(&rejected(InviteError::InviteRevoked)),
            MeshJoinFailureReason::InviteRevoked
        );
        assert_eq!(
            reason(&rejected(InviteError::InviteConsumed)),
            MeshJoinFailureReason::InviteConsumed
        );
        assert_eq!(
            reason(&rejected(InviteError::Expired)),
            MeshJoinFailureReason::InviteExpired
        );
        assert_eq!(
            reason(&anyhow::Error::from(InviteError::Expired)),
            MeshJoinFailureReason::InviteExpired
        );
        assert_eq!(
            reason(&anyhow::anyhow!("something else")),
            MeshJoinFailureReason::Other
        );
    }

    #[test]
    fn join_reports_inviter_unreachable() {
        use crate::agent::remote::admission::AdmissionError;
        let error = anyhow::Error::from(AdmissionError::NoReachablePeer {
            inviter_peer_id: "p".into(),
            mesh_id: "p:m".into(),
            candidate_count: 1,
            attempts: 3,
            timeout: Duration::from_secs(15),
            last_error: "dial failed".into(),
        });
        assert_eq!(
            MeshJoinFailureReason::from_error(&error),
            MeshJoinFailureReason::InviterUnreachable
        );
        let wire = join_error(
            MeshJoinFailureReason::from_error(&error),
            format!("{error:#}"),
        );
        assert_eq!(reason_of(&wire), "inviter_unreachable");
        assert!(
            wire.data.unwrap()["error"]
                .as_str()
                .unwrap()
                .contains("not reachable")
        );
    }

    #[test]
    fn join_reports_revoked_invite() {
        // The inviter's own refusal, as it travels back to the joiner.
        let dir = tempfile::tempdir().unwrap();
        let key = key();
        let mut store = InviteStore::load_or_create(&dir.path().join("invites.json")).unwrap();
        let invite = store
            .create_invite(
                &key,
                &key.public().to_peer_id().to_string(),
                None,
                None,
                1,
                Default::default(),
            )
            .unwrap();
        store.revoke(&invite.grant.invite_id).unwrap();
        let denied = store
            .admit_peer(&invite.grant.invite_id, "joiner", &key, None)
            .unwrap_err();
        let rejection =
            crate::agent::remote::node_manager::AdmissionRejection::Denied(denied.to_string());
        let error = anyhow::Error::from(crate::agent::remote::admission::AdmissionError::from(
            rejection,
        ));
        let wire = join_error(
            MeshJoinFailureReason::from_error(&error),
            format!("{error:#}"),
        );
        assert_eq!(reason_of(&wire), "invite_revoked");
    }

    #[tokio::test]
    async fn join_reports_mesh_not_running() {
        let dir = tempfile::tempdir().unwrap();
        config_dir_for_mesh_off(dir.path());
        let agent = mesh_off_agent().await;
        let invite = invite_named(&key(), "studio");
        let error = join(
            &agent,
            MeshJoinRequest {
                invite: invite.to_url(),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(reason_of(&error), "mesh_not_running");
        assert!(agent.mesh().is_none());
    }

    #[tokio::test]
    async fn joining_twice_notifies_once() {
        let dir = tempfile::tempdir().unwrap();
        let invite = invite_named(&key(), "studio");
        let (agent, _) = agent_with_mesh(dir.path(), &[&mesh_id_of(&invite)], &[]).await;
        let mut updates = agent.subscribe_ext_notifications();

        for _ in 0..2 {
            let info = join(
                &agent,
                MeshJoinRequest {
                    invite: invite.to_url(),
                },
            )
            .await
            .unwrap();
            assert!(info.already_joined);
        }
        // Publishing the agent may announce its models; no membership changed.
        while let Ok(update) = updates.try_recv() {
            assert_ne!(
                update.method.as_ref(),
                crate::acp::shared::QMT_NOTIFICATION_MESH_JOINED,
                "an idempotent join announces no join"
            );
        }
    }

    /// A client that timed out asks again while its first join is still being
    /// admitted: the second waits for the first, then finds the mesh joined
    /// instead of spending the (single-use) invite again.
    #[tokio::test]
    async fn a_second_join_waits_for_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let invite = invite_named(&key(), "studio");
        let mesh_id = mesh_id_of(&invite);
        let (agent, _) = agent_with_mesh(dir.path(), &[], &[]).await;
        let agent = std::sync::Arc::new(agent);
        // Stands for the first join, still in flight.
        let first = crate::agent::handle::remote_connect::RemoteConnectGate::acquire(
            &agent.remote_state().join_gates,
            &mesh_id,
        )
        .await;
        let second = tokio::spawn({
            let agent = agent.clone();
            let invite = invite.to_url();
            async move { join(&agent, MeshJoinRequest { invite }).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!second.is_finished(), "the second join waits for the first");

        // The first join is admitted and lets go.
        let token = querymt_remote::invite::MembershipToken::issue(
            mesh_id.clone(),
            "joiner",
            &key(),
            "invite".to_string(),
            Default::default(),
            0,
        )
        .unwrap();
        let mesh = agent.mesh().unwrap();
        let store = mesh.mesh_state_store().unwrap();
        store
            .write()
            .upsert_joined_mesh(token, None, vec![])
            .unwrap();
        drop(first);

        let info = tokio::time::timeout(Duration::from_secs(5), second)
            .await
            .expect("no second admission")
            .unwrap()
            .unwrap();
        assert!(info.already_joined);
    }

    #[tokio::test]
    async fn leaving_one_mesh_keeps_the_other() {
        let dir = tempfile::tempdir().unwrap();
        let (agent, state_path) =
            agent_with_mesh(dir.path(), &["a:one", "b:two"], &["host:mine"]).await;
        let scopes = |status: MeshStatusInfo| {
            let mut ids: Vec<_> = status
                .scopes
                .into_iter()
                .filter(|s| s.kind == "iroh")
                .map(|s| s.id)
                .collect();
            ids.sort();
            ids
        };
        assert_eq!(
            scopes(status(&agent).await),
            ["a:one", "b:two", "host:mine"]
        );
        // The status tells joined meshes (which can be left) from hosted ones,
        // with each mesh's name: saved, or else carried by its ID (the hosted
        // mesh here was saved without one).
        let mut roles: Vec<_> = status(&agent)
            .await
            .scopes
            .into_iter()
            .filter(|s| s.kind == "iroh")
            .map(|s| (s.id, s.role, s.name))
            .collect();
        roles.sort();
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            roles,
            [
                ("a:one".to_string(), some("member"), some("one")),
                ("b:two".to_string(), some("member"), some("two")),
                ("host:mine".to_string(), some("host"), some("mine")),
            ]
        );

        let left = leave(
            &agent,
            LeaveMeshRequest {
                mesh_id: "a:one".into(),
                forget_peers: false,
            },
        )
        .await
        .unwrap();
        assert!(left.left);
        assert!(left.forgotten_peers.is_empty());
        assert_eq!(scopes(status(&agent).await), ["b:two", "host:mine"]);
        // A restart reads the saved state: the agent stays out of A.
        let saved = MeshStateStore::peek_active_mesh_ids(&state_path).unwrap();
        assert!(!saved.contains(&"a:one".to_string()));
        assert!(saved.contains(&"b:two".to_string()));
        // Load the saved file into a fresh store, as bootstrap does on restart
        // (one swarm per process, so the runtime itself cannot be rebooted
        // here). Its active meshes are the scopes the restarted agent joins.
        let restart_dir = tempfile::tempdir().unwrap();
        let restart_path = restart_dir.path().join("identity.key.mesh_state.json");
        std::fs::copy(&state_path, &restart_path).unwrap();
        let mut reloaded = MeshStateStore::shared(&restart_path)
            .unwrap()
            .read()
            .active_mesh_ids();
        reloaded.sort();
        assert_eq!(reloaded, ["b:two", "host:mine"]);

        // Leaving again, or leaving a mesh this agent hosts, does nothing.
        for id in ["a:one", "host:mine"] {
            let again = leave(
                &agent,
                LeaveMeshRequest {
                    mesh_id: id.into(),
                    forget_peers: true,
                },
            )
            .await
            .unwrap();
            assert!(!again.left, "{id}");
        }
        assert!(
            MeshStateStore::peek_active_mesh_ids(&state_path)
                .unwrap()
                .contains(&"host:mine".to_string())
        );
    }

    #[tokio::test]
    async fn leaving_a_mesh_never_joined_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (agent, state_path) = agent_with_mesh(dir.path(), &["a:one"], &[]).await;
        let before = std::fs::read(&state_path).unwrap();
        let mut updates = agent.subscribe_ext_notifications();

        let left = leave(
            &agent,
            LeaveMeshRequest {
                mesh_id: "x:never".into(),
                forget_peers: false,
            },
        )
        .await
        .unwrap();
        assert!(!left.left);
        assert_eq!(std::fs::read(&state_path).unwrap(), before);
        assert!(updates.try_recv().is_err());
    }

    #[tokio::test]
    async fn leaving_notifies_other_clients() {
        let dir = tempfile::tempdir().unwrap();
        let (agent, _) = agent_with_mesh(dir.path(), &["a:one"], &[]).await;
        let mut other_client = agent.subscribe_ext_notifications();

        leave(
            &agent,
            LeaveMeshRequest {
                mesh_id: "a:one".into(),
                forget_peers: false,
            },
        )
        .await
        .unwrap();
        // Leaving also drops the mesh's cached catalogs, which is announced
        // on its own (`models/changed`); the membership change must follow.
        let update = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let update = other_client.recv().await.unwrap();
                if update.method.as_ref() == crate::acp::shared::QMT_NOTIFICATION_MESH_LEFT {
                    break update;
                }
            }
        })
        .await
        .expect("a mesh/left notification");
        let params: serde_json::Value = serde_json::from_str(update.params.get()).unwrap();
        assert_eq!(params["mesh_id"], "a:one");
        assert_eq!(
            params["peer_id"],
            agent.mesh().unwrap().peer_id().to_string(),
            "like mesh/joined, it names this node"
        );
    }

    #[tokio::test]
    async fn leaving_and_forgetting_removes_only_that_meshs_saved_sharing() {
        use querymt_remote::NodeId;
        use querymt_remote::invite::PeerEntry;
        use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};

        let dir = tempfile::tempdir().unwrap();
        let (agent, _) = agent_with_mesh(dir.path(), &["a:one", "b:two"], &[]).await;
        let mesh = agent.mesh().unwrap();
        let host = NodeId::from_peer_id(*mesh.peer_id());
        let only_a = NodeId::from_peer_id(libp2p::PeerId::random());
        let shared = NodeId::from_peer_id(libp2p::PeerId::random());
        let entry = |node: &NodeId| PeerEntry {
            peer_id: node.to_string(),
            addrs: vec![format!("/p2p/{node}")],
        };
        {
            // As admission and the routes of each mesh record them.
            let state = mesh.mesh_state_store().unwrap();
            let mut state = state.write();
            state
                .record_member_peers("a:one", vec![entry(&only_a), entry(&shared)])
                .unwrap();
            state
                .record_member_peers("b:two", vec![entry(&shared)])
                .unwrap();
        }
        let store = mesh.quota_store();
        for peer in [&only_a, &shared] {
            let key = PeerGrantKey {
                host: host.clone(),
                peer: peer.clone(),
            };
            store
                .replace_grant(&key, uuid::Uuid::nil(), PeerGrant::Full)
                .await
                .unwrap();
        }

        let left = leave(
            &agent,
            LeaveMeshRequest {
                mesh_id: "a:one".into(),
                forget_peers: true,
            },
        )
        .await
        .unwrap();
        assert!(left.left);
        assert_eq!(left.forgotten_peers, vec![only_a.to_string()]);
        assert!(left.failed_peers.is_empty());
        assert_eq!(
            store.managed_peers(&host).await.unwrap(),
            vec![shared.clone()],
            "a machine B still shares keeps its sharing"
        );

        // Leaving again retries only what is left to forget: nothing here.
        let again = leave(
            &agent,
            LeaveMeshRequest {
                mesh_id: "a:one".into(),
                forget_peers: true,
            },
        )
        .await
        .unwrap();
        assert!(!again.left, "the mesh was already left");
        assert!(again.forgotten_peers.is_empty());
        assert!(again.failed_peers.is_empty());
        assert_eq!(store.managed_peers(&host).await.unwrap(), vec![shared]);
    }

    fn peer_entry(node: &querymt_remote::NodeId) -> querymt_remote::invite::PeerEntry {
        querymt_remote::invite::PeerEntry {
            peer_id: node.to_string(),
            addrs: vec![format!("/p2p/{node}")],
        }
    }

    async fn grant_full(mesh: &crate::agent::remote::MeshHandle, peer: &querymt_remote::NodeId) {
        use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};
        let key = PeerGrantKey {
            host: querymt_remote::NodeId::from_peer_id(*mesh.peer_id()),
            peer: peer.clone(),
        };
        mesh.quota_store()
            .replace_grant(&key, uuid::Uuid::nil(), PeerGrant::Full)
            .await
            .unwrap();
    }

    /// `mesh-invite-acp / A LAN peer is not a member`: a peer reached on the
    /// LAN, and one only an older saved list of the mesh names (older
    /// versions saved every routed peer there), keep their sharing; a
    /// confirmed member of the mesh alone is forgotten.
    #[tokio::test]
    async fn leaving_does_not_forget_a_peer_that_was_never_a_member() {
        use querymt_remote::NodeId;

        let dir = tempfile::tempdir().unwrap();
        let (agent, _) = agent_with_mesh(dir.path(), &["a:one"], &[]).await;
        let mesh = agent.mesh().unwrap();
        let host = NodeId::from_peer_id(*mesh.peer_id());
        let member = NodeId::from_peer_id(libp2p::PeerId::random());
        let lan_only = NodeId::from_peer_id(libp2p::PeerId::random());
        let legacy_lan = NodeId::from_peer_id(libp2p::PeerId::random());
        {
            let state = mesh.mesh_state_store().unwrap();
            let mut state = state.write();
            state
                .record_member_peers("a:one", vec![peer_entry(&member)])
                .unwrap();
            // As an older version saved it: unscoped, without member evidence.
            let mut known = state.known_peers_for_mesh("a:one");
            known.push(peer_entry(&legacy_lan));
            state.update_known_peers("a:one", known).unwrap();
        }
        for peer in [&member, &lan_only, &legacy_lan] {
            grant_full(&mesh, peer).await;
        }

        let left = leave(
            &agent,
            LeaveMeshRequest {
                mesh_id: "a:one".into(),
                forget_peers: true,
            },
        )
        .await
        .unwrap();
        assert!(left.left);
        assert_eq!(left.forgotten_peers, vec![member.to_string()]);
        let mut kept = mesh.quota_store().managed_peers(&host).await.unwrap();
        kept.sort_by_key(|node| node.to_string());
        let mut expected = vec![lan_only, legacy_lan];
        expected.sort_by_key(|node| node.to_string());
        assert_eq!(kept, expected, "never-members keep their sharing");
    }

    /// Make every save of the mesh state at `path` fail, deterministically:
    /// a directory takes the file's place. Returns the file's bytes, for
    /// [`unblock_saves`].
    fn block_saves(path: &std::path::Path) -> Vec<u8> {
        let saved = std::fs::read(path).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::create_dir(path).unwrap();
        saved
    }

    fn unblock_saves(path: &std::path::Path, saved: Vec<u8>) {
        std::fs::remove_dir(path).unwrap();
        std::fs::write(path, saved).unwrap();
    }

    /// `mesh-invite-acp / Forgetting is retried`: a forget that failed is
    /// done by the next leave with forgetting, and named then. A repeated
    /// leave whose intent to forget cannot be saved removes nothing and
    /// fails, and the earlier leave stands.
    #[tokio::test]
    async fn a_forget_that_failed_is_retried_by_leaving_again() {
        use querymt_remote::NodeId;

        let dir = tempfile::tempdir().unwrap();
        let (agent, state_path) = agent_with_mesh(dir.path(), &["a:one"], &[]).await;
        let mesh = agent.mesh().unwrap();
        let state = mesh.mesh_state_store().unwrap().clone();
        let host = NodeId::from_peer_id(*mesh.peer_id());
        let member = NodeId::from_peer_id(libp2p::PeerId::random());
        state
            .write()
            .record_member_peers("a:one", vec![peer_entry(&member)])
            .unwrap();
        grant_full(&mesh, &member).await;
        let leave_forgetting = || {
            leave(
                &agent,
                LeaveMeshRequest {
                    mesh_id: "a:one".into(),
                    forget_peers: true,
                },
            )
        };
        let left = leave(
            &agent,
            LeaveMeshRequest {
                mesh_id: "a:one".into(),
                forget_peers: false,
            },
        )
        .await
        .unwrap();
        assert!(left.left);

        // The intent cannot be saved: nothing is removed.
        let saved = block_saves(&state_path);
        let refused = leave_forgetting().await;
        unblock_saves(&state_path, saved);
        assert!(refused.is_err());
        assert!(state.read().forget_pending_mesh_ids().is_empty());
        assert_eq!(
            state.read().get("a:one").unwrap().status,
            querymt_remote::MeshStatus::Left
        );
        assert_eq!(
            mesh.quota_store().managed_peers(&host).await.unwrap(),
            vec![member.clone()]
        );

        // The intent is saved; the removal of the sharing then cannot be.
        state.write().set_forget_pending("a:one", true).unwrap();
        let saved = block_saves(&state_path);
        let failed = leave_forgetting().await;
        unblock_saves(&state_path, saved);
        let failed = failed.unwrap();
        assert_eq!(failed.failed_peers, vec![member.to_string()]);
        assert!(failed.forgotten_peers.is_empty());
        assert_eq!(state.read().forget_pending_mesh_ids(), ["a:one"]);
        assert_eq!(
            mesh.quota_store().managed_peers(&host).await.unwrap(),
            vec![member.clone()],
            "still saved"
        );

        let mut updates = agent.subscribe_ext_notifications();
        let retried = leave_forgetting().await.unwrap();
        assert!(!retried.left, "the mesh stays left");
        assert_eq!(retried.forgotten_peers, vec![member.to_string()]);
        assert!(retried.failed_peers.is_empty());
        assert!(state.read().forget_pending_mesh_ids().is_empty());
        assert!(
            mesh.quota_store()
                .managed_peers(&host)
                .await
                .unwrap()
                .is_empty()
        );
        // `mesh-invite-acp / Leaving a left mesh again`: nothing was left now.
        tokio::time::sleep(Duration::from_millis(100)).await;
        while let Ok(update) = updates.try_recv() {
            assert_ne!(
                update.method.as_ref(),
                crate::acp::shared::QMT_NOTIFICATION_MESH_LEFT,
                "only `left: true` announces a leave"
            );
        }
    }

    /// `mesh-invite-acp / The teardown is still pending`: a route of the left
    /// mesh itself, not torn down yet, is no other way to reach a peer, so
    /// the peer is forgotten at once.
    #[tokio::test]
    async fn a_peer_routed_only_through_the_left_mesh_is_forgotten_at_once() {
        use querymt_remote::NodeId;

        let dir = tempfile::tempdir().unwrap();
        let (agent, _) = agent_with_mesh(dir.path(), &["a:one"], &[]).await;
        let mesh = agent.mesh().unwrap();
        let host = NodeId::from_peer_id(*mesh.peer_id());
        let member = NodeId::from_peer_id(libp2p::PeerId::random());
        mesh.mesh_state_store()
            .unwrap()
            .write()
            .record_member_peers("a:one", vec![peer_entry(&member)])
            .unwrap();
        grant_full(&mesh, &member).await;
        mesh.inject_iroh_route_for_test(*member.as_peer_id(), "a:one");
        // The swarm gone, nothing drops the mesh's routes.
        mesh.shutdown().await;

        let left = leave(
            &agent,
            LeaveMeshRequest {
                mesh_id: "a:one".into(),
                forget_peers: true,
            },
        )
        .await
        .unwrap();
        assert!(left.left && left.unconfirmed);
        assert_eq!(left.forgotten_peers, vec![member.to_string()]);
        assert!(left.failed_peers.is_empty());
        assert!(
            mesh.quota_store()
                .managed_peers(&host)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// `mesh-invite-acp / Forgetting is retried`: the intent to forget is
    /// saved with the leave, so sharing that could not be removed then is
    /// removed when the agent starts, without any call from a client; a
    /// rejoin in between cancels it.
    #[tokio::test]
    async fn a_forget_that_failed_is_resumed_when_the_agent_starts() {
        use querymt_remote::NodeId;

        let dir = tempfile::tempdir().unwrap();
        let (agent, state_path) = agent_with_mesh(dir.path(), &["a:one"], &[]).await;
        let mesh = agent.mesh().unwrap();
        let state = mesh.mesh_state_store().unwrap().clone();
        let host = NodeId::from_peer_id(*mesh.peer_id());
        let member = NodeId::from_peer_id(libp2p::PeerId::random());
        state
            .write()
            .record_member_peers("a:one", vec![peer_entry(&member)])
            .unwrap();
        grant_full(&mesh, &member).await;
        // The leave saves the intent; the removal itself then fails.
        state
            .write()
            .mark_left_forgetting("a:one", true, Vec::new())
            .unwrap();
        let saved = block_saves(&state_path);
        agent.ensure_mesh_published(None).await.unwrap();
        unblock_saves(&state_path, saved);
        assert_eq!(
            state.read().forget_pending_mesh_ids(),
            ["a:one"],
            "kept while the removal fails"
        );
        assert_eq!(
            mesh.quota_store().managed_peers(&host).await.unwrap(),
            vec![member.clone()]
        );

        // The next start removes it, and the mark with it.
        agent.ensure_mesh_published(None).await.unwrap();
        assert!(
            mesh.quota_store()
                .managed_peers(&host)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(state.read().forget_pending_mesh_ids().is_empty());
    }

    /// A join forgets nothing: forgetting a left mesh's peers is resumed at
    /// start only, so a join (of that mesh again, or any other) never removes
    /// sharing before its admission.
    #[tokio::test]
    async fn a_join_does_not_resume_forgetting() {
        use querymt_remote::NodeId;

        let dir = tempfile::tempdir().unwrap();
        let invite = invite_named(&key(), "studio");
        let mesh_id = mesh_id_of(&invite);
        let (agent, state_path) = agent_with_mesh(dir.path(), &["a:one"], &[]).await;
        save_joined(&state_path, &mesh_id);
        let mesh = agent.mesh().unwrap();
        let state = mesh.mesh_state_store().unwrap().clone();
        let host = NodeId::from_peer_id(*mesh.peer_id());
        let member = NodeId::from_peer_id(libp2p::PeerId::random());
        state
            .write()
            .record_member_peers("a:one", vec![peer_entry(&member)])
            .unwrap();
        grant_full(&mesh, &member).await;
        state
            .write()
            .mark_left_forgetting("a:one", true, Vec::new())
            .unwrap();

        let info = join(
            &agent,
            MeshJoinRequest {
                invite: invite.to_url(),
            },
        )
        .await
        .unwrap();
        assert!(info.already_joined);
        assert_eq!(
            mesh.quota_store().managed_peers(&host).await.unwrap(),
            vec![member.clone()],
            "kept"
        );
        assert_eq!(state.read().forget_pending_mesh_ids(), ["a:one"]);
    }

    /// A rejoin cancels a forgetting still to do: the peers are members again.
    #[test]
    fn a_rejoin_cancels_the_forgetting_of_a_left_mesh() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.key.mesh_state.json");
        save_joined(&path, "a:one");
        let store = MeshStateStore::shared(&path).unwrap();
        assert!(
            store
                .write()
                .mark_left_forgetting("a:one", true, Vec::new())
                .unwrap()
        );
        assert_eq!(store.read().forget_pending_mesh_ids(), ["a:one"]);
        let token = querymt_remote::invite::MembershipToken::issue(
            "a:one".to_string(),
            "joiner",
            &key(),
            "invite".to_string(),
            Default::default(),
            0,
        )
        .unwrap();
        store
            .write()
            .upsert_joined_mesh(token, None, vec![])
            .unwrap();
        assert!(store.read().forget_pending_mesh_ids().is_empty());
        // Saved too: a restart does not forget the rejoined mesh's peers.
        let reread = std::fs::read_to_string(&path).unwrap();
        assert!(!reread.contains("forget_pending"), "{reread}");
    }

    /// `mesh-invite-acp / The swarm does not answer`, through the API: the
    /// reply is `left` and `unconfirmed`, the leave is saved, and (as only
    /// `left: true` does) `querymt/mesh/left` is sent.
    #[tokio::test]
    async fn a_leave_the_runtime_never_confirms_is_saved_and_announced() {
        let dir = tempfile::tempdir().unwrap();
        let (agent, state_path) = agent_with_mesh(dir.path(), &["a:one", "b:two"], &[]).await;
        let mut other_client = agent.subscribe_ext_notifications();
        // Its swarm gone, the runtime can acknowledge no teardown.
        agent.mesh().unwrap().shutdown().await;

        let left = tokio::time::timeout(
            Duration::from_secs(10),
            leave(
                &agent,
                LeaveMeshRequest {
                    mesh_id: "a:one".into(),
                    forget_peers: false,
                },
            ),
        )
        .await
        .expect("the wait is bounded")
        .unwrap();
        assert!(left.left);
        assert!(left.unconfirmed);
        let wire = serde_json::to_value(&left).unwrap();
        assert_eq!(wire["unconfirmed"], true);

        // A restart reads the leave.
        let saved = MeshStateStore::peek_active_mesh_ids(&state_path).unwrap();
        assert_eq!(saved, ["b:two"]);

        let update = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let update = other_client.recv().await.unwrap();
                if update.method.as_ref() == crate::acp::shared::QMT_NOTIFICATION_MESH_LEFT {
                    break update;
                }
            }
        })
        .await
        .expect("a mesh/left notification");
        let params: serde_json::Value = serde_json::from_str(update.params.get()).unwrap();
        assert_eq!(params["mesh_id"], "a:one");
    }

    /// A mesh saved as joined but not published (as an older run could
    /// leave it) is published by the next join, without a second admission.
    #[tokio::test]
    async fn a_join_of_a_saved_but_unpublished_mesh_publishes_it() {
        let dir = tempfile::tempdir().unwrap();
        let invite = invite_named(&key(), "studio");
        let mesh_id = mesh_id_of(&invite);
        let (agent, state_path) = agent_with_mesh(dir.path(), &[], &[]).await;
        // What the cancelled join did: publish this agent's actors, then save
        // the membership, and no more.
        agent.ensure_mesh_published(None).await.unwrap();
        save_joined(&state_path, &mesh_id);
        assert!(!agent.mesh_scope_published(&mesh_id));

        let info = join(
            &agent,
            MeshJoinRequest {
                invite: invite.to_url(),
            },
        )
        .await
        .unwrap();
        assert!(info.already_joined, "no admission");
        assert!(agent.mesh_scope_published(&mesh_id));
        assert!(agent.mesh().unwrap().active_scopes().contains(
            &crate::agent::remote::MeshScopeId::Iroh {
                mesh_id: mesh_id.clone()
            }
        ));
    }

    /// The inviter accepts a single-use invite, but the membership cannot be
    /// saved: the accepted token is kept (the membership stays inactive), and
    /// the retry saves it without asking the inviter again, which would be
    /// refused now that the invite is used up.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_membership_whose_save_failed_is_saved_on_retry_without_the_invite() {
        let dir = tempfile::tempdir().unwrap();
        let (agent, state_path) = agent_with_mesh(dir.path(), &[], &[]).await;
        agent.ensure_mesh_published(None).await.unwrap();
        let mesh = agent.mesh().unwrap();
        let invite = mesh
            .create_invite(Some("studio".into()), None, Some(1), false)
            .unwrap();
        let mesh_id = mesh_id_of(&invite);
        let scope = crate::agent::remote::MeshScopeId::Iroh {
            mesh_id: mesh_id.clone(),
        };
        // This node answers its own admission, as the inviter.
        let actor = agent
            .remote_state()
            .local_actor_refs
            .get()
            .unwrap()
            .node_manager
            .clone();
        let actor_name = crate::agent::remote::scope::scoped_node_manager_for_peer(
            &scope,
            &mesh.peer_id().to_string(),
        );
        mesh.register_actor(actor, actor_name.clone()).await;
        let store = mesh.mesh_state_store().unwrap().clone();
        let joined = |store: &MeshStateStore| {
            store
                .get(&mesh_id)
                .is_some_and(|entry| entry.membership_token.is_some())
        };

        // Saves fail: the state file's place is taken by a directory.
        std::fs::remove_file(&state_path).unwrap();
        std::fs::create_dir(&state_path).unwrap();
        let failed = tokio::time::timeout(
            Duration::from_secs(10),
            crate::api::mesh::admit_via_invite_on_runtime(&mesh, &invite),
        )
        .await
        .unwrap();
        assert!(failed.is_err(), "the save failed");
        assert!(!joined(&store.read()), "no membership in memory");
        assert!(
            store.read().pending_admission(&mesh_id).is_some(),
            "the accepted token is kept for the retry"
        );

        std::fs::remove_dir(&state_path).unwrap();
        tokio::time::timeout(
            Duration::from_secs(10),
            crate::api::mesh::admit_via_invite_on_runtime(&mesh, &invite),
        )
        .await
        .unwrap()
        .expect("saved without asking the inviter again");
        mesh.deregister_actor(&actor_name);
        assert!(joined(&store.read()));
        assert!(store.read().pending_admission(&mesh_id).is_none());
        assert!(
            MeshStateStore::peek_active_mesh_ids(&state_path)
                .unwrap()
                .contains(&mesh_id),
            "saved to the file"
        );
    }

    /// With mesh off, the preview reads the state of the configured identity
    /// (its own file, as a mesh start would), not the default one.
    #[tokio::test]
    async fn preview_with_mesh_off_reads_the_configured_identitys_state() {
        let config_dir = tempfile::tempdir().unwrap();
        let default_path = config_dir_for_mesh_off(config_dir.path());
        let identity_dir = tempfile::tempdir().unwrap();
        let identity = identity_dir.path().join("custom.key");
        let invite = invite_named(&key(), "studio");
        let custom_path = querymt_remote::mesh_state_path(Some(&identity)).unwrap();
        assert_ne!(custom_path, default_path);
        save_joined(&custom_path, &mesh_id_of(&invite));
        let before = std::fs::read(&custom_path).unwrap();
        let agent = mesh_off_agent().await;

        assert!(
            !inspect(&agent, &invite).await.already_joined,
            "default identity"
        );
        agent.set_mesh_identity_file(Some(identity));
        assert!(inspect(&agent, &invite).await.already_joined);
        assert_eq!(std::fs::read(&custom_path).unwrap(), before, "read only");
        assert!(!default_path.exists(), "the default file is not created");
    }
}
