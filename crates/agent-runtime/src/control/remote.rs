use crate::LocalAgentHandle;
use agent_client_protocol::Error;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteNodeInfo {
    pub id: String,
    pub label: String,
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_sessions: Option<u32>,
    pub transport: String,
    pub last_seen_at: Option<String>,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteSessionInfo {
    pub id: String,
    pub node_id: String,
    pub node_label: Option<String>,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub updated_at: Option<String>,
    pub profile_id: Option<String>,
    pub profile_label: Option<String>,
    pub model_id: Option<String>,
    /// Owner-reported runtime state: `idle`, `running`, `waiting`,
    /// `cancel_requested`, `active` (live, status unavailable) or `persisted`
    /// (not loaded on the owner).
    #[serde(default)]
    pub runtime_state: Option<String>,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteSessionListInfo {
    pub node_id: String,
    pub sessions: Vec<RemoteSessionInfo>,
    pub next_offset: Option<u32>,
    pub total_count: u32,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteSessionsRequest {
    pub node_id: String,
    #[serde(default)]
    pub offset: Option<u32>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRemoteSessionRequest {
    pub node_id: String,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default = "default_attach")]
    pub attach: bool,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachRemoteSessionRequest {
    pub node_id: String,
    pub session_id: String,
    /// ACP-style `_meta`; `_meta.querymt.loadWindow` requests a windowed load.
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "any")]
    pub meta: Option<serde_json::Map<String, serde_json::Value>>,
}

impl AttachRemoteSessionRequest {
    pub fn load_window(&self) -> Option<crate::session::history_window::LoadWindow> {
        crate::session::history_window::load_window_from_meta(self.meta.as_ref())
    }
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DismissRemoteSessionRequest {
    pub session_id: String,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteSessionAttachInfo {
    pub session_id: String,
    pub node_id: String,
    pub attached: bool,
    #[typeshare(serialized_as = "Array<any>")]
    pub config_options: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_label: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "any")]
    pub snapshot: Option<serde_json::Value>,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteSessionDismissInfo {
    pub success: bool,
    pub session_id: String,
}

fn default_attach() -> bool {
    true
}

/// The attach response of an opened remote session.
#[cfg(feature = "remote")]
fn remote_attach_info(
    session_id: String,
    node_id: String,
    opened: crate::agent::handle::model_registry::OpenedRemoteSession,
) -> RemoteSessionAttachInfo {
    let config_options = opened
        .config_options
        .into_iter()
        .filter_map(|option| {
            serde_json::to_value(option)
                .map_err(|error| {
                    tracing::warn!(session_id, error = %error, "could not serialize remote configuration option");
                })
                .ok()
        })
        .collect();
    let profile = opened.profile;
    RemoteSessionAttachInfo {
        session_id,
        node_id,
        attached: opened.attachment.is_attached(),
        config_options,
        profile_id: profile
            .as_ref()
            .map(|value| value.as_ref().map(|value| value.profile_id.clone())),
        profile_label: profile.map(|value| value.map(|value| value.profile_label)),
        snapshot: Some(opened.snapshot),
    }
}

/// Map an owner snapshot to the control DTO without substituting local profile data.
#[cfg(feature = "remote")]
fn remote_snapshot_to_info(
    node_id: &str,
    session: crate::agent::remote::RemoteSessionSnapshot,
) -> RemoteSessionInfo {
    let updated_at =
        time::OffsetDateTime::from_unix_timestamp(session.updated_at.unwrap_or(session.created_at))
            .ok()
            .and_then(|ts| {
                ts.format(&time::format_description::well_known::Rfc3339)
                    .ok()
            });
    RemoteSessionInfo {
        id: session.session_id,
        node_id: node_id.to_string(),
        node_label: Some(session.peer_label),
        title: session.title,
        cwd: session.cwd,
        updated_at,
        profile_id: session.profile_id,
        profile_label: session.profile_label,
        model_id: None,
        runtime_state: session.runtime_state,
    }
}

pub async fn list_remote_nodes(agent: &LocalAgentHandle) -> Vec<RemoteNodeInfo> {
    #[cfg(feature = "remote")]
    {
        return agent
            .list_remote_nodes()
            .await
            .into_iter()
            .map(|node| RemoteNodeInfo {
                id: node.node_id.to_string(),
                label: node.hostname,
                capabilities: node.capabilities,
                active_sessions: node.active_sessions.map(|count| {
                    crate::agent::utils::u32_from_usize(count, "active_sessions", None)
                }),
                transport: "unknown".to_string(),
                last_seen_at: None,
            })
            .collect();
    }

    #[cfg(not(feature = "remote"))]
    {
        let _ = agent;
        Vec::new()
    }
}

pub async fn list_remote_sessions(
    agent: &LocalAgentHandle,
    request: RemoteSessionsRequest,
) -> Result<RemoteSessionListInfo, Error> {
    #[cfg(feature = "remote")]
    {
        let nm_ref = agent.find_node_manager(&request.node_id).await?;
        let response = agent
            .list_remote_sessions(&nm_ref, request.offset, request.limit)
            .await?;
        Ok(RemoteSessionListInfo {
            node_id: request.node_id.clone(),
            sessions: response
                .sessions
                .into_iter()
                .map(|session| remote_snapshot_to_info(&request.node_id, session))
                .collect(),
            next_offset: response.next_offset,
            total_count: response.total_count,
        })
    }

    #[cfg(not(feature = "remote"))]
    {
        let _ = agent;
        let _ = request;
        Err(Error::method_not_found())
    }
}

pub async fn create_remote_session(
    agent: &LocalAgentHandle,
    request: CreateRemoteSessionRequest,
) -> Result<RemoteSessionAttachInfo, Error> {
    #[cfg(feature = "remote")]
    {
        let nm_ref = agent.find_node_manager(&request.node_id).await?;
        let response = agent
            .create_remote_session_with_profile(
                &nm_ref,
                request.cwd.clone(),
                request.profile_id.clone(),
            )
            .await?;

        if !request.attach {
            return Ok(RemoteSessionAttachInfo {
                session_id: response.session_id,
                node_id: request.node_id,
                attached: false,
                config_options: Vec::new(),
                profile_id: None,
                profile_label: None,
                snapshot: None,
            });
        }

        let opened = agent
            .open_remote_session_for_ext(
                &request.node_id,
                &response.session_id,
                Some(response.handoff),
                None,
                Some(nm_ref),
            )
            .await?;
        Ok(remote_attach_info(
            response.session_id,
            request.node_id,
            opened,
        ))
    }

    #[cfg(not(feature = "remote"))]
    {
        let _ = agent;
        let _ = request;
        Err(Error::method_not_found())
    }
}

pub async fn attach_remote_session(
    agent: &LocalAgentHandle,
    request: AttachRemoteSessionRequest,
) -> Result<RemoteSessionAttachInfo, Error> {
    #[cfg(feature = "remote")]
    {
        let opened = agent
            .open_remote_session_for_ext(
                &request.node_id,
                &request.session_id,
                None,
                request.load_window(),
                None,
            )
            .await?;
        Ok(remote_attach_info(
            request.session_id,
            request.node_id,
            opened,
        ))
    }

    #[cfg(not(feature = "remote"))]
    {
        let _ = agent;
        let _ = request;
        Err(Error::method_not_found())
    }
}

pub async fn dismiss_remote_session(
    agent: &LocalAgentHandle,
    request: DismissRemoteSessionRequest,
) -> Result<RemoteSessionDismissInfo, Error> {
    #[cfg(feature = "remote")]
    {
        agent
            .detach_remote_session_attachment(&request.session_id, true)
            .await;

        let store = agent.config.provider.history_store();
        // Held across the deletion: no sync of this session writes coverage
        // or rows meanwhile, and no replacement state hydrates half-deleted
        // storage.
        let sync_lock = agent
            .config
            .event_sink
            .lock_remote_sync(&request.session_id)
            .await;
        store
            .remove_remote_session_bookmark(&request.session_id)
            .await
            .map_err(|e| {
                Error::internal_error().data(serde_json::json!({"error": e.to_string()}))
            })?;
        // The dismissal deleted this node's copy unless a local session has
        // the same id; only then is the cached sync state stale. When the
        // check fails, forgetting is the safe choice: it costs a re-hydration.
        let local = matches!(store.get_session(&request.session_id).await, Ok(Some(_)));
        if !local {
            agent.config.event_sink.forget_remote_sync(&sync_lock);
        }
        drop(sync_lock);

        Ok(RemoteSessionDismissInfo {
            success: true,
            session_id: request.session_id,
        })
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

    #[test]
    fn remote_snapshot_info_carries_owner_runtime_state() {
        let info = remote_snapshot_to_info(
            "node-1",
            crate::agent::remote::RemoteSessionSnapshot {
                session_id: "s-1".into(),
                actor_id: 7,
                cwd: None,
                created_at: 0,
                updated_at: None,
                title: None,
                profile_id: None,
                profile_label: None,
                peer_label: "lstr".into(),
                runtime_state: Some("idle".into()),
                parent_session_id: None,
                fork_origin: None,
            },
        );
        assert_eq!(info.runtime_state.as_deref(), Some("idle"));
        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(json["runtime_state"], "idle");
        // Older owners omit the field.
        let legacy: RemoteSessionInfo =
            serde_json::from_value(serde_json::json!({"id": "s", "node_id": "n"})).unwrap();
        assert!(legacy.runtime_state.is_none());
    }
}
