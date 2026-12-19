//! The mesh as the provider of the `EndpointResolver` port (design D9): says
//! whether a mesh is active and when that changes, from the provider's mesh
//! slot.

use crate::attachments::{
    InstalledRemoteAttachment, RemoteState, cleanup_installed_remote_attachment,
};
use crate::handle::remote_connect::RemoteConnectCoordinatorInternalExt as _;
use crate::handle::remote_connect::RemoteConnectInternalExt as _;
use crate::handle::remote_connect::{
    RemoteConnectGate, RemoteConnectOptions, RemoteConnectReason, RemoteReplacePolicy,
};
use crate::handle::remote_history::RemoteHistoryInternalExt as _;
use crate::handle::remote_mesh::RemoteMeshExt as _;
use crate::handle::remote_mesh::RemoteMeshInternalExt as _;
use crate::handle::remote_session_load::RemoteSessionLoadInternalExt as _;
use crate::handle::remote_sessions::RemoteSessionsExt as _;
use crate::handle::remote_sessions::RemoteSessionsInternalExt as _;
use crate::session_listing;
use crate::{MeshHandle, NodeId};
use async_trait::async_trait;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use querymt_agent_core::delegation::roster::RemoteMember;
use querymt_agent_core::protocol::LoadSessionResponse;
use querymt_agent_core::protocol::{
    ForkSessionRequest, ForkSessionResponse, ResumeSessionResponse,
};
use querymt_agent_kernel::agent::AgentRuntime;
use querymt_agent_kernel::agent::session_registry::SessionRegistry;
use querymt_agent_kernel::error::AgentError;
use querymt_agent_kernel::extension::{
    AcpRemoteQuery, ConnectedRemoteSession, DeleteHold, EndpointResolver, InstalledEndpoint,
    NewRemoteSchedule, RemoteSessionConnectError, RemoteSessionOwner, ScheduleAction,
    SessionEndpoint, SessionOwnerLookupError,
};
use querymt_agent_kernel::session::acp_listing::{AcpSessionListError, AcpSessionListPage};
use querymt_agent_kernel::session::domain_schedule::Schedule;
use querymt_agent_kernel::session::error::SessionError;
use querymt_agent_kernel::session::history_window::LoadWindow;
use querymt_agent_kernel::session::lifecycle::SessionLifecycle;
use querymt_agent_kernel::session::lifecycle::SessionLifecyclePatch;
use querymt_agent_kernel::session::store::{RemoteSessionBookmark, SessionStore};
use querymt_agent_protocol_types::session::listing::{SessionGroup, SessionSummary};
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
        runtime: &AgentRuntime,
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
        runtime: &AgentRuntime,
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
        runtime: &AgentRuntime,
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
        runtime: &AgentRuntime,
        bookmark: &RemoteSessionBookmark,
    ) -> Result<Arc<dyn SessionEndpoint>, AgentError> {
        // A delegated remote session belongs to its parent's delegation; it is
        // not a user session to bring back at startup.
        if bookmark.fork_origin
            == Some(querymt_agent_kernel::session::domain::ForkOrigin::Delegation)
        {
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

    async fn discover_session_owner(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
    ) -> Result<String, SessionOwnerLookupError> {
        // Listing also covers cold sessions that have no actor publication. A
        // hint is only used to address the normal access-checked connect path.
        if let Some(listed) = runtime.remote_state().listed_session_owners.get(session_id) {
            return Ok(listed.node_id);
        }
        let Some(mesh) = runtime.mesh() else {
            return Err(SessionOwnerLookupError::MeshNotRunning);
        };
        let budget = RemoteConnectReason::Open.connect_budget() / 3;
        match tokio::time::timeout(
            budget,
            AgentRuntime::lookup_remote_session_actor(&mesh, session_id, None),
        )
        .await
        {
            Ok(Ok(found)) => found
                .and_then(|(actor, _)| actor.id().peer_id().map(ToString::to_string))
                .ok_or(SessionOwnerLookupError::NotFound),
            Ok(Err(reason)) => Err(SessionOwnerLookupError::LookupFailed(format!(
                "Mesh session owner lookup failed: {reason}"
            ))),
            Err(_) => Err(SessionOwnerLookupError::LookupFailed(
                "Mesh session owner lookup timed out".into(),
            )),
        }
    }

    async fn load_remote_session(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        owner: RemoteSessionOwner,
        window: Option<LoadWindow>,
    ) -> Result<LoadSessionResponse, agent_client_protocol::Error> {
        runtime.load_remote_session(session_id, owner, window).await
    }

    async fn create_remote_schedule(
        &self,
        runtime: &AgentRuntime,
        node_id: &str,
        request: NewRemoteSchedule,
    ) -> Result<String, agent_client_protocol::Error> {
        let manager = runtime.find_node_manager(node_id).await?;
        let response = runtime
            .create_remote_schedule(
                &manager,
                crate::CreateRemoteSchedule {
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
        runtime: &AgentRuntime,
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
        runtime: &AgentRuntime,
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
        runtime: &AgentRuntime,
        query: AcpRemoteQuery,
        local: BoxFuture<'static, Result<AcpSessionListPage, AcpSessionListError>>,
    ) -> Result<AcpSessionListPage, AcpSessionListError> {
        session_listing::list_remote_acp(runtime, query, local).await
    }

    async fn remote_lifecycles(
        &self,
        runtime: &AgentRuntime,
        summaries: &[SessionSummary],
    ) -> HashMap<String, Option<SessionLifecycle>> {
        session_listing::remote_lifecycles(runtime, summaries).await
    }

    async fn merge_remote_bookmarks(
        &self,
        runtime: &AgentRuntime,
        session_store: &Arc<dyn SessionStore>,
        groups: &mut Vec<SessionGroup>,
    ) {
        session_listing::merge_remote_bookmarks(runtime, session_store, groups).await;
    }

    async fn merge_remote_live(&self, runtime: &AgentRuntime, groups: &mut Vec<SessionGroup>) {
        session_listing::merge_remote_live(runtime, groups).await;
    }

    async fn remote_lifecycle(
        &self,
        runtime: &AgentRuntime,
        node_id: &str,
        session_id: &str,
    ) -> Result<SessionLifecycle, SessionError> {
        let node_manager = runtime
            .find_node_manager(node_id)
            .await
            .map_err(remote_lifecycle_error)?;
        runtime
            .get_remote_session_lifecycle(&node_manager, session_id.to_owned())
            .await
            .map_err(remote_lifecycle_error)
    }

    async fn patch_remote_lifecycle(
        &self,
        runtime: &AgentRuntime,
        node_id: &str,
        session_id: &str,
        patch: SessionLifecyclePatch,
    ) -> Result<SessionLifecycle, SessionError> {
        let node_manager = runtime
            .find_node_manager(node_id)
            .await
            .map_err(remote_lifecycle_error)?;
        runtime
            .patch_remote_session_lifecycle(&node_manager, session_id.to_owned(), patch)
            .await
            .map_err(remote_lifecycle_error)
    }

    async fn fork_remote_session(
        &self,
        runtime: &AgentRuntime,
        node_id: &str,
        request: ForkSessionRequest,
    ) -> Result<ForkSessionResponse, agent_client_protocol::Error> {
        runtime.fork_remote_hosted_session(node_id, request).await
    }

    async fn resume_remote_session(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        owner: RemoteSessionOwner,
    ) -> Result<ResumeSessionResponse, agent_client_protocol::Error> {
        runtime
            .resume_remote_loaded_session(session_id, owner.node_id())
            .await
    }

    async fn stop_remote_session(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
    ) -> Result<(), agent_client_protocol::Error> {
        let bookmark = runtime
            .config
            .provider
            .history_store()
            .list_remote_session_bookmarks()
            .await
            .map_err(|e| agent_client_protocol::Error::internal_error().data(e.to_string()))?
            .into_iter()
            .find(|b| b.session_id == session_id);

        // Stopping the owner's runtime cancels its run; the owner's provider
        // client then cancels the stream on the provider host when the run
        // drops it. A viewer cannot control those streams, since provider
        // hosts only accept stream controls from the peer that opened the
        // stream.
        if let Some(bookmark) = bookmark {
            let node_manager = runtime.find_node_manager(&bookmark.node_id).await?;
            runtime
                .ask_node_manager::<_, agent_client_protocol::Error>(
                    &node_manager,
                    &crate::StopRemoteSessionRuntime {
                        session_id: session_id.to_string(),
                    },
                )
                .await?;
        }

        runtime
            .detach_remote_session_attachment(session_id, true)
            .await;
        Ok(())
    }

    async fn lock_for_delete(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
    ) -> Box<dyn DeleteHold> {
        Box::new(MeshDeleteHold {
            state: runtime.remote_state().clone(),
            gate: Some(runtime.lock_remote_connect(session_id).await),
            attachment: None,
        })
    }

    async fn open_delegation_session(
        &self,
        runtime: &AgentRuntime,
        member: &RemoteMember,
        cwd: Option<String>,
    ) -> Result<(String, Arc<dyn SessionEndpoint>), agent_client_protocol::Error> {
        runtime.open_remote_delegation_session(member, cwd).await
    }

    async fn set_member_session_lifecycle(
        &self,
        runtime: &AgentRuntime,
        member: &RemoteMember,
        session_id: &str,
        patch: SessionLifecyclePatch,
    ) -> Result<SessionLifecycle, SessionError> {
        runtime
            .set_remote_member_session_lifecycle(member, session_id, patch)
            .await
    }

    async fn remote_profiles(
        &self,
        runtime: &AgentRuntime,
        node_id: &str,
    ) -> Result<serde_json::Value, agent_client_protocol::Error> {
        runtime.remote_profiles(node_id).await
    }

    async fn remote_delegate_models(
        &self,
        runtime: &AgentRuntime,
        owner: RemoteSessionOwner,
        request: querymt_agent_kernel::control::delegate_models::DelegateModelsRequest,
    ) -> Result<
        querymt_agent_kernel::control::delegate_models::DelegateAssignmentsInfo,
        agent_client_protocol::Error,
    > {
        let node_id = delegate_owner_node(runtime, request.session_id.trim(), owner).await?;
        runtime.remote_delegate_models(&node_id, request).await
    }

    async fn remote_set_delegate_model(
        &self,
        runtime: &AgentRuntime,
        owner: RemoteSessionOwner,
        request: querymt_agent_kernel::control::delegate_models::SetDelegateModelRequest,
    ) -> Result<
        querymt_agent_kernel::control::delegate_models::SetDelegateModelResponse,
        agent_client_protocol::Error,
    > {
        let node_id = delegate_owner_node(runtime, request.session_id.trim(), owner).await?;
        runtime.remote_set_delegate_model(&node_id, request).await
    }

    async fn remote_reference_glance(
        &self,
        runtime: &AgentRuntime,
        id: &str,
        owner_node_id: &str,
    ) -> Result<
        Option<querymt_agent_protocol_types::session::reference::SessionGlance>,
        agent_client_protocol::Error,
    > {
        runtime.remote_reference_glance(id, owner_node_id).await
    }

    async fn read_remote_history_page(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        bookmark: &RemoteSessionBookmark,
        source: &querymt_agent_kernel::agent::handle::ext_session_history::HistorySource,
        position: i64,
        epoch: u64,
        window: &querymt_agent_kernel::session::history_window::LoadWindow,
    ) -> Result<
        (
            querymt_agent_kernel::session::history_window::WindowRead,
            Option<tokio::time::Instant>,
        ),
        agent_client_protocol::Error,
    > {
        runtime
            .read_remote_history_page(session_id, bookmark, source, position, epoch, window)
            .await
    }

    async fn ensure_remote_history_complete(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        bookmark: &RemoteSessionBookmark,
    ) -> Result<(), agent_client_protocol::Error> {
        runtime
            .ensure_remote_history_complete(session_id, bookmark)
            .await
    }

    async fn remote_prompt_records(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        events: &[querymt_agent_core::events::AgentEvent],
        deadline: tokio::time::Instant,
    ) -> Result<Vec<querymt_agent_kernel::session::load_snapshot::UserPromptRecord>, AgentError>
    {
        runtime
            .remote_prompt_records_for(session_id, events, deadline)
            .await
    }

    async fn remote_session_events(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        session_ref: &Arc<dyn SessionEndpoint>,
    ) -> Result<Option<Vec<querymt_agent_core::events::AgentEvent>>, AgentError> {
        runtime
            .remote_session_events_from_journal(session_id, session_ref)
            .await
    }

    fn parse_provider_node(&self, node: &str) -> Result<String, String> {
        NodeId::parse(node)
            .map(|node_id| node_id.to_string())
            .map_err(|err| {
                format!("Invalid provider node '{node}' for delegate model override: {err}")
            })
    }
}

/// What a delete holds of the mesh's state: the connect gate of the session
/// and the attachment the removal took.
struct MeshDeleteHold {
    state: Arc<RemoteState>,
    gate: Option<RemoteConnectGate>,
    attachment: Option<InstalledRemoteAttachment>,
}

#[async_trait]
impl DeleteHold for MeshDeleteHold {
    fn remove(&mut self, registry: &mut SessionRegistry, session_id: &str) {
        self.attachment = self
            .state
            .attachments()
            .take_or_remove(registry, session_id);
    }

    fn release(&mut self) {
        drop(self.gate.take());
    }

    async fn finish(mut self: Box<Self>) {
        if let Some(attachment) = self.attachment.take() {
            cleanup_installed_remote_attachment(attachment, true).await;
        }
    }
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "used as a `map_err` callback, so it must take the error by value"
)]
fn remote_lifecycle_error(error: agent_client_protocol::Error) -> SessionError {
    SessionError::InvalidOperation(format!(
        "Remote session lifecycle owner request failed: {error}"
    ))
}

/// The node a delegate-model request for `session_id` goes to. A discovered
/// owner is connected first, as an open would be (`dev`'s
/// `delegate_session_owner`): the connect is access-checked and records the
/// bookmark.
async fn delegate_owner_node(
    runtime: &AgentRuntime,
    session_id: &str,
    owner: RemoteSessionOwner,
) -> Result<String, agent_client_protocol::Error> {
    match owner {
        RemoteSessionOwner::Bookmarked(bookmark) => Ok(bookmark.node_id),
        RemoteSessionOwner::Discovered { node_id } => {
            runtime
                .ensure_remote_session_connected(
                    session_id,
                    Some(&node_id),
                    RemoteConnectReason::Open,
                )
                .await
                .map_err(|error| {
                    crate::handle::remote_sessions::with_error_session_id(
                        error.to_acp_error(),
                        session_id,
                    )
                })?;
            Ok(node_id)
        }
    }
}
