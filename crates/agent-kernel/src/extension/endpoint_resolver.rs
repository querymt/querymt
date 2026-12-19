use super::endpoint_connect::{ConnectedRemoteSession, RemoteSessionConnectError};
use super::schedule_control::ScheduleAction;
use super::session_endpoint::SessionEndpoint;
use crate::acp::protocol::{ForkSessionRequest, ForkSessionResponse, ResumeSessionResponse};
use crate::acp::protocol::{LoadSessionResponse, Meta};
use crate::agent::AgentRuntime;
use crate::agent::session_registry::SessionRegistry;
use crate::error::AgentError;
use crate::session::acp_listing::{AcpSessionListError, AcpSessionListPage, AcpSessionSource};
use crate::session::domain_schedule::{Schedule, ScheduleTrigger};
use crate::session::error::SessionError;
use crate::session::history_window::LoadWindow;
use crate::session::lifecycle::{SessionLifecycle, SessionLifecycleFilter, SessionLifecyclePatch};
use crate::session::projection::SessionScope;
use crate::session::store::{RemoteSessionBookmark, SessionStore};
use async_trait::async_trait;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use querymt_agent_core::delegation::roster::RemoteMember;
use querymt_agent_protocol_types::session::listing::{SessionGroup, SessionSummary};
use std::collections::HashMap;
use std::sync::Arc;

/// The attachment installed for a session hosted on another node.
#[derive(Clone)]
pub struct InstalledEndpoint {
    /// The endpoint the registry holds for the session.
    pub session_ref: Arc<dyn SessionEndpoint>,
    /// The generation of the attachment (its relay actor id).
    pub attachment_id: u64,
    /// The connection to the owner was lost since the attachment was last
    /// verified; it is checked before its next use.
    pub unverified: bool,
}

/// A schedule to create on another node.
#[derive(Debug, Clone)]
pub struct NewRemoteSchedule {
    /// The session of the owning node the schedule fires into.
    pub session_id: String,
    /// The prompt it submits.
    pub prompt: String,
    /// When it fires.
    pub trigger: ScheduleTrigger,
    /// The step limit of each run.
    pub max_steps: Option<u32>,
    /// The cost limit of each run, in US dollars.
    pub max_cost_usd: Option<f64>,
    /// How often it fires at most.
    pub max_runs: Option<u32>,
}

/// The owner of a session this node opens and does not host.
#[derive(Debug, Clone)]
pub enum RemoteSessionOwner {
    /// The bookmark this node keeps for the session.
    Bookmarked(RemoteSessionBookmark),
    /// The node [`EndpointResolver::discover_session_owner`] found. The
    /// first attach to it records the bookmark.
    Discovered {
        /// The owner's node id.
        node_id: String,
    },
}

impl RemoteSessionOwner {
    /// The owner's node id.
    pub fn node_id(&self) -> &str {
        match self {
            Self::Bookmarked(bookmark) => &bookmark.node_id,
            Self::Discovered { node_id } => node_id,
        }
    }
}

/// Why [`EndpointResolver::discover_session_owner`] names no owner. An owner
/// that is named but cannot be reached, or that denies access, is reported
/// by the load or resume that connects to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionOwnerLookupError {
    /// No reachable node owns the session.
    NotFound,
    /// No mesh is running, so no other node could be asked.
    MeshNotRunning,
    /// The lookup failed or did not answer in time. The message is the
    /// resolver's and is shown as is.
    LookupFailed(String),
}

impl SessionOwnerLookupError {
    /// The answer to the open of `session_id`: not found (`-32002`) for an
    /// owner that is not known, an internal error for a lookup that failed or
    /// timed out; the data carries the message and the session id.
    pub fn into_acp_error(self, session_id: &str) -> agent_client_protocol::Error {
        let (code, message) = match self {
            Self::NotFound => (
                agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND,
                "Session not found locally or on any reachable mesh peer".to_string(),
            ),
            Self::MeshNotRunning => (
                agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND,
                "Session not found locally; mesh is not running".to_string(),
            ),
            Self::LookupFailed(message) => {
                (agent_client_protocol::ErrorCode::INTERNAL_ERROR, message)
            }
        };
        agent_client_protocol::Error::new(code, &message).data(serde_json::json!({
            "message": message,
            "sessionId": session_id,
        }))
    }
}

/// What an ACP `session/list` request asks of the nodes other than this one.
/// The kernel reads the request's filters; the resolver reads the rest of the
/// meta (the nodes to list) and the cursor, which is its own format.
#[derive(Debug, Clone)]
pub struct AcpRemoteQuery {
    /// `_meta.querymt.sessionSource`.
    pub source: AcpSessionSource,
    /// The request's meta.
    pub meta: Option<Meta>,
    /// The request's cursor.
    pub cursor: Option<String>,
    /// The requested working directory, normalized.
    pub cwd: Option<String>,
    /// The requested session scope.
    pub scope: SessionScope,
    /// The lifecycle filter.
    pub lifecycle: SessionLifecycleFilter,
    /// The request filters on pinned sessions.
    pub pinned: bool,
}

/// Where sessions and schedules other than local ones can be reached (design
/// D9). Single port, provided by the mesh.
///
/// The kernel holds only what it hosts. A session it does not host, a schedule
/// of another node and the question whether a mesh is active go through this
/// port; with no provider every node is this one and there is nothing else to
/// reach. The members that act take the runtime that asks, which owns the
/// registry and the stores the provider works on.
///
/// **After its provider stopped** the port answers as before: the mesh state
/// it reads belongs to the runtime, not to the started extension.
#[async_trait]
pub trait EndpointResolver: Send + Sync + 'static {
    /// Whether a mesh is active now.
    fn mesh_active(&self) -> bool;

    /// Yields whether a mesh is active each time that changes, starting
    /// with the next change. The stream ends when the provider is gone.
    fn mesh_changes(&self) -> BoxStream<'static, bool>;

    /// This node's id on the mesh; `None` while no mesh is active.
    fn local_node_id(&self) -> Option<String>;

    /// The attachment installed for `session_id`, when its session is hosted
    /// on another node and attached.
    async fn installed(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
    ) -> Option<InstalledEndpoint>;

    /// Reaches the session `session_id` on `node_id` for an operation: the
    /// installed attachment is reused, else the owner is connected.
    ///
    /// # Errors
    ///
    /// The typed connect failure.
    async fn connect_for_operation(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        node_id: &str,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError>;

    /// Replaces the attachment generation `attachment_id` that failed at the
    /// transport level, within `deadline` when there is one. A newer
    /// generation installed meanwhile is reused. The caller decides whether
    /// to repeat its request on the result.
    ///
    /// # Errors
    ///
    /// The typed connect failure.
    async fn replace_failed(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        attachment_id: u64,
        node_id: Option<&str>,
        windowed: bool,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError>;

    /// Brings a bookmarked remote session back at startup.
    ///
    /// # Errors
    ///
    /// The session is a delegated one (not reattached) or its owner could not
    /// be connected.
    async fn reattach_from_bookmark(
        &self,
        runtime: &AgentRuntime,
        bookmark: &RemoteSessionBookmark,
    ) -> Result<Arc<dyn SessionEndpoint>, AgentError>;

    /// The node that owns `session_id`, a session that is neither on this
    /// node nor bookmarked: an owner a recent listing reported, else one the
    /// mesh finds. A routing answer only; the load or resume that follows
    /// connects through the access-checked path.
    ///
    /// # Errors
    ///
    /// No owner is known, no mesh is running, or the lookup failed or timed
    /// out.
    async fn discover_session_owner(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
    ) -> Result<String, SessionOwnerLookupError>;

    /// Answers `session/load` for a session another node owns: attaches to
    /// `owner` (or serves the last known copy of a bookmarked session when
    /// it cannot be reached) and returns the snapshot of the session's state
    /// in the response's meta. The first attach to a discovered owner
    /// records the bookmark.
    ///
    /// # Errors
    ///
    /// The owner refuses the load, or neither the owner nor a local copy can
    /// serve it; the error data carries the session id.
    async fn load_remote_session(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        owner: RemoteSessionOwner,
        window: Option<LoadWindow>,
    ) -> Result<LoadSessionResponse, agent_client_protocol::Error>;

    /// Creates a schedule on `node_id`; the owner's id of the new schedule.
    ///
    /// # Errors
    ///
    /// No mesh, no such node or the owner refuses.
    async fn create_remote_schedule(
        &self,
        runtime: &AgentRuntime,
        node_id: &str,
        request: NewRemoteSchedule,
    ) -> Result<String, agent_client_protocol::Error>;

    /// The schedules of `node_id`, optionally of one session.
    ///
    /// # Errors
    ///
    /// No mesh, no such node or the owner refuses.
    async fn remote_schedules(
        &self,
        runtime: &AgentRuntime,
        node_id: &str,
        session_id: Option<String>,
    ) -> Result<Vec<Schedule>, agent_client_protocol::Error>;

    /// Applies `action` to a schedule of `node_id`.
    ///
    /// # Errors
    ///
    /// No mesh, no such node or the owner refuses.
    async fn apply_remote_schedule(
        &self,
        runtime: &AgentRuntime,
        node_id: &str,
        schedule_public_id: String,
        action: ScheduleAction,
    ) -> Result<(), agent_client_protocol::Error>;

    /// Answers an ACP `session/list` request. `local` lists this node's own
    /// sessions; the resolver reads it when the request asks for them, and
    /// adds the sessions of the nodes the request names. A request that
    /// names no node and does not ask for the remote source is the local
    /// page.
    ///
    /// # Errors
    ///
    /// An invalid cursor or filter combination, or an owner that cannot give
    /// a lifecycle-filtered page.
    async fn list_remote_acp(
        &self,
        runtime: &AgentRuntime,
        query: AcpRemoteQuery,
        local: BoxFuture<'static, Result<AcpSessionListPage, AcpSessionListError>>,
    ) -> Result<AcpSessionListPage, AcpSessionListError>;

    /// The lifecycle of each session of `summaries` that another node owns,
    /// keyed by session id; `None` for a session whose owner did not answer
    /// in time.
    async fn remote_lifecycles(
        &self,
        runtime: &AgentRuntime,
        summaries: &[SessionSummary],
    ) -> HashMap<String, Option<SessionLifecycle>>;

    /// Adds the sessions of other nodes the runtime knows from attachments
    /// and bookmarks to `groups`.
    async fn merge_remote_bookmarks(
        &self,
        runtime: &AgentRuntime,
        session_store: &Arc<dyn SessionStore>,
        groups: &mut Vec<SessionGroup>,
    );

    /// Adds the sessions the connected nodes list now to `groups`.
    async fn merge_remote_live(&self, runtime: &AgentRuntime, groups: &mut Vec<SessionGroup>);

    /// Reads the lifecycle of `session_id` from its owner `node_id`, without
    /// attaching an actor.
    ///
    /// # Errors
    ///
    /// The owner cannot be reached or refuses.
    async fn remote_lifecycle(
        &self,
        runtime: &AgentRuntime,
        node_id: &str,
        session_id: &str,
    ) -> Result<SessionLifecycle, SessionError>;

    /// Patches the lifecycle of `session_id` on its owner `node_id`, without
    /// attaching an actor.
    ///
    /// # Errors
    ///
    /// The owner cannot be reached or refuses.
    async fn patch_remote_lifecycle(
        &self,
        runtime: &AgentRuntime,
        node_id: &str,
        session_id: &str,
        patch: SessionLifecyclePatch,
    ) -> Result<SessionLifecycle, SessionError>;

    /// `session/fork` of a session another node owns: the owner forks it, so
    /// the fork is remote too.
    ///
    /// # Errors
    ///
    /// The owner cannot be reached or refuses the fork.
    async fn fork_remote_session(
        &self,
        runtime: &AgentRuntime,
        node_id: &str,
        request: ForkSessionRequest,
    ) -> Result<ForkSessionResponse, agent_client_protocol::Error>;

    /// `session/resume` of a session `owner` owns: its mode and
    /// configuration come from one owner control read.
    ///
    /// # Errors
    ///
    /// The owner cannot be reached; the error data carries the session id.
    async fn resume_remote_session(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        owner: RemoteSessionOwner,
    ) -> Result<ResumeSessionResponse, agent_client_protocol::Error>;

    /// Stops the runtime of a session another node owns (the owner cancels
    /// its run) and detaches the local attachment.
    ///
    /// # Errors
    ///
    /// The owner cannot be reached or refuses.
    async fn stop_remote_session(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
    ) -> Result<(), agent_client_protocol::Error>;

    /// Holds off every connect and attachment install of `session_id` until
    /// the hold is released, for a permanent delete. Taken after the
    /// session's materialization guard.
    async fn lock_for_delete(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
    ) -> Box<dyn DeleteHold>;

    /// Opens a session for a delegation to a member on another node; the
    /// session is attached through `runtime`, which owns the delegation.
    ///
    /// # Errors
    ///
    /// The peer cannot be resolved or refuses the session.
    async fn open_delegation_session(
        &self,
        runtime: &AgentRuntime,
        member: &RemoteMember,
        cwd: Option<String>,
    ) -> Result<(String, Arc<dyn SessionEndpoint>), agent_client_protocol::Error>;

    /// Sets the persisted lifecycle of a delegation session that lives on the
    /// node of a remote member, without loading its actor.
    ///
    /// # Errors
    ///
    /// The member's node cannot be reached or refuses.
    async fn set_member_session_lifecycle(
        &self,
        runtime: &AgentRuntime,
        member: &RemoteMember,
        session_id: &str,
        patch: SessionLifecyclePatch,
    ) -> Result<SessionLifecycle, SessionError>;

    /// Checks the provider node a delegate model override names and returns
    /// its canonical form.
    ///
    /// # Errors
    ///
    /// The text of the failure, which delegation reports to its parent.
    fn parse_provider_node(&self, node: &str) -> Result<String, String>;

    /// The glance of the session `id` that the node `owner_node_id` owns;
    /// `None` when that node does not answer in time or is not the owner the
    /// local store records.
    ///
    /// # Errors
    ///
    /// The local store cannot be read.
    async fn remote_reference_glance(
        &self,
        runtime: &AgentRuntime,
        id: &str,
        owner_node_id: &str,
    ) -> Result<
        Option<querymt_agent_protocol_types::session::reference::SessionGlance>,
        agent_client_protocol::Error,
    >;

    /// Reads the page before `position` of a remote session's history,
    /// transferring the uncovered part of its range first. Returns the page
    /// and the deadline the transfer keeps.
    ///
    /// # Errors
    ///
    /// The owner refuses, cannot be reached or the transfer times out.
    #[expect(
        clippy::too_many_arguments,
        reason = "the runtime that owns the stores, the session, its bookmark and source, and the page: one call of the history handler"
    )]
    async fn read_remote_history_page(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        bookmark: &RemoteSessionBookmark,
        source: &crate::agent::handle::ext_session_history::HistorySource,
        position: i64,
        epoch: u64,
        window: &crate::session::history_window::LoadWindow,
    ) -> Result<
        (
            crate::session::history_window::WindowRead,
            Option<tokio::time::Instant>,
        ),
        agent_client_protocol::Error,
    >;

    /// Makes the whole history of a remote session local.
    ///
    /// # Errors
    ///
    /// The owner refuses, cannot be reached or the transfer times out.
    async fn ensure_remote_history_complete(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        bookmark: &RemoteSessionBookmark,
    ) -> Result<(), agent_client_protocol::Error>;

    /// The records of the prompts in `events`, read from the owner until
    /// `deadline`; nothing is stored locally.
    ///
    /// # Errors
    ///
    /// The owner denies access.
    async fn remote_prompt_records(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        events: &[querymt_agent_core::events::AgentEvent],
        deadline: tokio::time::Instant,
    ) -> Result<Vec<crate::session::load_snapshot::UserPromptRecord>, AgentError>;

    /// The events of a remote session for history restore and replay, read
    /// from the local journal after the sync barrier; `None` when the session
    /// is not a remote session with a bookmark.
    ///
    /// # Errors
    ///
    /// The journal cannot be read.
    async fn remote_session_events(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        session_ref: &Arc<dyn SessionEndpoint>,
    ) -> Result<Option<Vec<querymt_agent_core::events::AgentEvent>>, AgentError>;

    /// The profiles of the node `node_id` (`querymt/profiles` with a node).
    ///
    /// # Errors
    ///
    /// The node cannot be reached or refuses.
    async fn remote_profiles(
        &self,
        runtime: &AgentRuntime,
        node_id: &str,
    ) -> Result<serde_json::Value, agent_client_protocol::Error>;

    /// The delegate model assignments of a session that `owner` owns, as seen
    /// from this node; a discovered owner is first connected, as for an open.
    ///
    /// # Errors
    ///
    /// The owner cannot be connected or reached, or refuses.
    async fn remote_delegate_models(
        &self,
        runtime: &AgentRuntime,
        owner: RemoteSessionOwner,
        request: crate::control::delegate_models::DelegateModelsRequest,
    ) -> Result<
        crate::control::delegate_models::DelegateAssignmentsInfo,
        agent_client_protocol::Error,
    >;

    /// Sets a delegate model of a session that `owner` owns; connects as above.
    ///
    /// # Errors
    ///
    /// The owner cannot be connected or reached, or refuses.
    async fn remote_set_delegate_model(
        &self,
        runtime: &AgentRuntime,
        owner: RemoteSessionOwner,
        request: crate::control::delegate_models::SetDelegateModelRequest,
    ) -> Result<
        crate::control::delegate_models::SetDelegateModelResponse,
        agent_client_protocol::Error,
    >;
}

/// What a permanent delete holds of the mesh's state for its session.
#[async_trait]
pub trait DeleteHold: Send {
    /// Under the registry's lock: removes the session's entry and keeps its
    /// attachment, if it has one.
    fn remove(&mut self, registry: &mut SessionRegistry, session_id: &str);

    /// Releases the hold on connects.
    fn release(&mut self);

    /// Cleans up the attachment `remove` kept. Needs no lock.
    async fn finish(self: Box<Self>);
}
