use super::endpoint_connect::{ConnectedRemoteSession, RemoteSessionConnectError};
use super::schedule_control::ScheduleAction;
use super::session_endpoint::SessionEndpoint;
use crate::acp::protocol::{ForkSessionRequest, ForkSessionResponse, ResumeSessionResponse};
use crate::acp::protocol::{LoadSessionResponse, Meta};
use crate::agent::LocalAgentHandle;
use crate::agent::session_registry::SessionRegistry;
use crate::api::sessions::{
    AcpSessionListError, AcpSessionListPage, AcpSessionSource, SessionGroup, SessionSummary,
};
use crate::error::AgentError;
use crate::session::domain_schedule::{Schedule, ScheduleTrigger};
use crate::session::error::SessionError;
use crate::session::history_window::LoadWindow;
use crate::session::lifecycle::{SessionLifecycle, SessionLifecycleFilter, SessionLifecyclePatch};
use crate::session::projection::SessionScope;
use crate::session::store::{RemoteSessionBookmark, SessionStore};
use async_trait::async_trait;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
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
        runtime: &LocalAgentHandle,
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
        runtime: &LocalAgentHandle,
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
        runtime: &LocalAgentHandle,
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
        runtime: &LocalAgentHandle,
        bookmark: &RemoteSessionBookmark,
    ) -> Result<Arc<dyn SessionEndpoint>, AgentError>;

    /// Answers `session/load` for a session another node owns, as
    /// `bookmark` records: attaches to the owner (or serves the last known
    /// copy when it cannot be reached) and returns the snapshot of the
    /// session's state in the response's meta.
    ///
    /// # Errors
    ///
    /// The owner refuses the load, or neither the owner nor a local copy can
    /// serve it.
    async fn load_remote_session(
        &self,
        runtime: &LocalAgentHandle,
        session_id: &str,
        bookmark: RemoteSessionBookmark,
        window: Option<LoadWindow>,
    ) -> Result<LoadSessionResponse, agent_client_protocol::Error>;

    /// Creates a schedule on `node_id`; the owner's id of the new schedule.
    ///
    /// # Errors
    ///
    /// No mesh, no such node or the owner refuses.
    async fn create_remote_schedule(
        &self,
        runtime: &LocalAgentHandle,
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
        runtime: &LocalAgentHandle,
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
        runtime: &LocalAgentHandle,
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
        runtime: &LocalAgentHandle,
        query: AcpRemoteQuery,
        local: BoxFuture<'static, Result<AcpSessionListPage, AcpSessionListError>>,
    ) -> Result<AcpSessionListPage, AcpSessionListError>;

    /// The lifecycle of each session of `summaries` that another node owns,
    /// keyed by session id; `None` for a session whose owner did not answer
    /// in time.
    async fn remote_lifecycles(
        &self,
        runtime: &LocalAgentHandle,
        summaries: &[SessionSummary],
    ) -> HashMap<String, Option<SessionLifecycle>>;

    /// Adds the sessions of other nodes the runtime knows from attachments
    /// and bookmarks to `groups`.
    async fn merge_remote_bookmarks(
        &self,
        runtime: &LocalAgentHandle,
        session_store: &Arc<dyn SessionStore>,
        groups: &mut Vec<SessionGroup>,
    );

    /// Adds the sessions the connected nodes list now to `groups`.
    async fn merge_remote_live(&self, runtime: &LocalAgentHandle, groups: &mut Vec<SessionGroup>);

    /// Reads the lifecycle of `session_id` from its owner `node_id`, without
    /// attaching an actor.
    ///
    /// # Errors
    ///
    /// The owner cannot be reached or refuses.
    async fn remote_lifecycle(
        &self,
        runtime: &LocalAgentHandle,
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
        runtime: &LocalAgentHandle,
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
        runtime: &LocalAgentHandle,
        node_id: &str,
        request: ForkSessionRequest,
    ) -> Result<ForkSessionResponse, agent_client_protocol::Error>;

    /// `session/resume` of a session another node owns, as `bookmark`
    /// records: its mode and configuration come from one owner control read.
    ///
    /// # Errors
    ///
    /// The owner cannot be reached.
    async fn resume_remote_session(
        &self,
        runtime: &LocalAgentHandle,
        session_id: &str,
        bookmark: RemoteSessionBookmark,
    ) -> Result<ResumeSessionResponse, agent_client_protocol::Error>;

    /// Stops the runtime of a session another node owns (the owner cancels
    /// its run) and detaches the local attachment.
    ///
    /// # Errors
    ///
    /// The owner cannot be reached or refuses.
    async fn stop_remote_session(
        &self,
        runtime: &LocalAgentHandle,
        session_id: &str,
    ) -> Result<(), agent_client_protocol::Error>;

    /// Holds off every connect and attachment install of `session_id` until
    /// the hold is released, for a permanent delete. Taken after the
    /// session's materialization guard.
    async fn lock_for_delete(
        &self,
        runtime: &LocalAgentHandle,
        session_id: &str,
    ) -> Box<dyn DeleteHold>;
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
