//! The mesh as the provider of the `EndpointResolver` port (design D9): says
//! whether a mesh is active and when that changes, from the provider's mesh
//! slot.

use crate::acp::protocol::LoadSessionResponse;
use crate::agent::LocalAgentHandle;
use crate::agent::handle::remote_connect::{
    RemoteConnectOptions, RemoteConnectReason, RemoteReplacePolicy,
};
use crate::agent::remote::session_listing;
use crate::agent::remote::{MeshHandle, NodeId};
use crate::api::sessions::{AcpSessionListError, AcpSessionListPage, SessionGroup, SessionSummary};
use crate::error::AgentError;
use crate::extension::{
    AcpRemoteQuery, ConnectedRemoteSession, EndpointResolver, InstalledEndpoint, NewRemoteSchedule,
    RemoteSessionConnectError, ScheduleAction, SessionEndpoint,
};
use crate::session::domain_schedule::Schedule;
use crate::session::history_window::LoadWindow;
use crate::session::lifecycle::SessionLifecycle;
use crate::session::store::{RemoteSessionBookmark, SessionStore};
use async_trait::async_trait;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::watch;

/// Reads the mesh slot of a `SessionProvider`.
pub(crate) struct MeshEndpoints {
    mesh: watch::Sender<Option<Arc<MeshHandle>>>,
}

impl MeshEndpoints {
    pub(crate) fn new(mesh: watch::Sender<Option<Arc<MeshHandle>>>) -> Self {
        Self { mesh }
    }
}

#[async_trait]
impl EndpointResolver for MeshEndpoints {
    fn mesh_active(&self) -> bool {
        self.mesh.borrow().is_some()
    }

    fn mesh_changes(&self) -> BoxStream<'static, bool> {
        let changes = self.mesh.subscribe();
        Box::pin(futures_util::stream::unfold(
            changes,
            |mut changes| async move {
                changes.changed().await.ok()?;
                let active = changes.borrow_and_update().is_some();
                Some((active, changes))
            },
        ))
    }

    fn local_node_id(&self) -> Option<String> {
        self.mesh
            .borrow()
            .as_ref()
            .map(|mesh| NodeId::from_peer_id(*mesh.peer_id()).to_string())
    }

    async fn installed(
        &self,
        runtime: &LocalAgentHandle,
        session_id: &str,
    ) -> Option<InstalledEndpoint> {
        let registry = runtime.registry.lock().await;
        let snapshot = runtime
            .remote_state()
            .attachments()
            .snapshot(&registry, session_id)?;
        Some(InstalledEndpoint {
            session_ref: snapshot.session_ref,
            attachment_id: snapshot.attachment_id,
            unverified: snapshot.unverified,
        })
    }

    async fn connect_for_operation(
        &self,
        runtime: &LocalAgentHandle,
        session_id: &str,
        node_id: &str,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError> {
        runtime
            .connect_remote_session(
                session_id,
                RemoteConnectOptions {
                    node_hint: Some(node_id),
                    peer_label: None,
                    preferred_scope: None,
                    reason: RemoteConnectReason::OperationRecovery,
                    replace: RemoteReplacePolicy::ReuseIfPresent,
                    handoff: None,
                    windowed: false,
                    fork_origin: None,
                },
            )
            .await
    }

    async fn replace_failed(
        &self,
        runtime: &LocalAgentHandle,
        session_id: &str,
        attachment_id: u64,
        node_id: Option<&str>,
        windowed: bool,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError> {
        runtime
            .replace_failed_remote_attachment(
                session_id,
                attachment_id,
                node_id,
                windowed,
                deadline,
            )
            .await
    }

    /// Attempt to re-attach a remote session through the shared coordinator.
    async fn reattach_from_bookmark(
        &self,
        runtime: &LocalAgentHandle,
        bookmark: &RemoteSessionBookmark,
    ) -> Result<Arc<dyn SessionEndpoint>, AgentError> {
        // A delegated remote session belongs to its parent's delegation; it is
        // not a user session to bring back at startup.
        if bookmark.fork_origin == Some(crate::session::domain::ForkOrigin::Delegation) {
            return Err(AgentError::Internal(format!(
                "session {} is a delegated remote session and is not reattached",
                bookmark.session_id
            )));
        }
        runtime
            .ensure_remote_session_connected(
                &bookmark.session_id,
                Some(&bookmark.node_id),
                RemoteConnectReason::StartupReattach,
            )
            .await
            .map(|connected| connected.session_ref)
            .map_err(|error| AgentError::RemoteActor(error.to_string()))
    }

    async fn load_remote_session(
        &self,
        runtime: &LocalAgentHandle,
        session_id: &str,
        bookmark: RemoteSessionBookmark,
        window: Option<LoadWindow>,
    ) -> Result<LoadSessionResponse, agent_client_protocol::Error> {
        runtime
            .load_bookmarked_remote_session(session_id, bookmark, window)
            .await
    }

    async fn create_remote_schedule(
        &self,
        runtime: &LocalAgentHandle,
        node_id: &str,
        request: NewRemoteSchedule,
    ) -> Result<String, agent_client_protocol::Error> {
        let manager = runtime.find_node_manager(node_id).await?;
        let response = runtime
            .create_remote_schedule(
                &manager,
                crate::agent::remote::CreateRemoteSchedule {
                    session_id: request.session_id,
                    prompt: request.prompt,
                    trigger: request.trigger,
                    max_steps: request.max_steps,
                    max_cost_usd: request.max_cost_usd,
                    max_runs: request.max_runs,
                },
            )
            .await?;
        Ok(response.schedule_public_id)
    }

    async fn remote_schedules(
        &self,
        runtime: &LocalAgentHandle,
        node_id: &str,
        session_id: Option<String>,
    ) -> Result<Vec<Schedule>, agent_client_protocol::Error> {
        let manager = runtime.find_node_manager(node_id).await?;
        Ok(runtime
            .list_remote_schedules(&manager, session_id)
            .await?
            .schedules)
    }

    async fn apply_remote_schedule(
        &self,
        runtime: &LocalAgentHandle,
        node_id: &str,
        schedule_public_id: String,
        action: ScheduleAction,
    ) -> Result<(), agent_client_protocol::Error> {
        let manager = runtime.find_node_manager(node_id).await?;
        match action {
            ScheduleAction::Pause => {
                runtime
                    .pause_remote_schedule(&manager, schedule_public_id)
                    .await
            }
            ScheduleAction::Resume => {
                runtime
                    .resume_remote_schedule(&manager, schedule_public_id)
                    .await
            }
            ScheduleAction::Trigger => {
                runtime
                    .trigger_remote_schedule(&manager, schedule_public_id)
                    .await
            }
            ScheduleAction::Delete => {
                runtime
                    .delete_remote_schedule(&manager, schedule_public_id)
                    .await
            }
        }
    }

    async fn list_remote_acp(
        &self,
        runtime: &LocalAgentHandle,
        query: AcpRemoteQuery,
        local: BoxFuture<'static, Result<AcpSessionListPage, AcpSessionListError>>,
    ) -> Result<AcpSessionListPage, AcpSessionListError> {
        session_listing::list_remote_acp(runtime, query, local).await
    }

    async fn remote_lifecycles(
        &self,
        runtime: &LocalAgentHandle,
        summaries: &[SessionSummary],
    ) -> HashMap<String, Option<SessionLifecycle>> {
        session_listing::remote_lifecycles(runtime, summaries).await
    }

    async fn merge_remote_bookmarks(
        &self,
        runtime: &LocalAgentHandle,
        session_store: &Arc<dyn SessionStore>,
        groups: &mut Vec<SessionGroup>,
    ) {
        session_listing::merge_remote_bookmarks(runtime, session_store, groups).await;
    }

    async fn merge_remote_live(&self, runtime: &LocalAgentHandle, groups: &mut Vec<SessionGroup>) {
        session_listing::merge_remote_live(runtime, groups).await;
    }
}
