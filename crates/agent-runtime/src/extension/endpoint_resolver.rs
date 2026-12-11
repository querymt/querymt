use super::endpoint_connect::{ConnectedRemoteSession, RemoteSessionConnectError};
use super::schedule_control::ScheduleAction;
use super::session_endpoint::SessionEndpoint;
use crate::acp::protocol::LoadSessionResponse;
use crate::agent::LocalAgentHandle;
use crate::error::AgentError;
use crate::session::domain_schedule::{Schedule, ScheduleTrigger};
use crate::session::history_window::LoadWindow;
use crate::session::store::RemoteSessionBookmark;
use async_trait::async_trait;
use futures_util::stream::BoxStream;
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
}
