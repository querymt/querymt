//! `LocalAgentHandle`: the handle of a local agent, bundling shared config, the kameo session registry, and
//! connection-level mutable state.

pub(crate) mod admin_cancel;
pub(crate) mod agent_handle_impl;
pub(crate) mod core;
pub(crate) mod delegation_hold;
pub(crate) mod ext;
pub(crate) mod ext_auth;
pub(crate) mod ext_mesh;
pub(crate) mod ext_models;
pub(crate) mod ext_plugins;
pub(crate) mod ext_profiles;
pub(crate) mod ext_recipes;
pub(crate) mod ext_remote;
pub(crate) mod ext_roster;
pub(crate) mod ext_schedules;
pub(crate) mod ext_session_history;
pub(crate) mod ext_session_ops;
pub(crate) mod ext_worktree_ops;
#[cfg(test)]
mod mcp_resume_tests;
pub(crate) mod model_registry;
#[cfg(feature = "remote")]
pub(crate) mod remote_connect;
pub(crate) mod remote_mesh;
pub(crate) mod remote_nodes;
pub(crate) mod remote_sessions;
pub(crate) mod roster_changes;
#[cfg(test)]
mod roster_ext_tests;
#[doc(hidden)]
pub mod runtime_observation;
pub(crate) mod scheduler;
pub(crate) mod send_agent_config;
pub(crate) mod send_agent_impl;
pub(crate) mod send_agent_lifecycle;
pub(crate) mod session_config;
pub(crate) mod session_control;
pub(crate) mod session_lifecycle;
pub(crate) mod session_operation;
pub(crate) mod utils;

pub(crate) use self::session_control::SessionHost;
use crate::acp::client_bridge::ClientBridgeSender;
use crate::acp::protocol::{
    AuthenticateRequest, AuthenticateResponse, CancelNotification, CloseSessionRequest,
    CloseSessionResponse, DeleteSessionRequest, DeleteSessionResponse, Error, ExtNotification,
    ExtRequest, ExtResponse, ForkSessionRequest, ForkSessionResponse, InitializeRequest,
    InitializeResponse, ListSessionsRequest, ListSessionsResponse, LoadSessionRequest,
    LoadSessionResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse,
    ResumeSessionRequest, ResumeSessionResponse, SessionConfigOption, SetSessionModelRequest,
    SetSessionModelResponse,
};
use crate::agent::agent_config::AgentConfig;
use crate::agent::core::{AgentMode, ClientState};
use crate::agent::remote::SessionActorRef;
use crate::agent::session_materializer::{
    PreallocatedWorkspace, PreparedSessionResult, SessionMaterializer,
};
use crate::agent::session_registry::SessionRegistry;
use crate::middleware::CompositeDriver;
use crate::profile_host::ProfileRuntimeHost;
use crate::send_agent::SendAgent;
use crate::session::store::LLMConfig;
use crate::tools::ToolRegistry;
use anyhow::Result;
use arc_swap::ArcSwap;
use async_trait::async_trait;
use kameo::actor::ActorRef;
use parking_lot::Mutex as ParkingMutex;
use querymt::LLMParams;
use querymt::chat::ReasoningEffort;
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_index::WorkspaceIndexManagerActor;
use querymt_agent_services::event_fanout::EventFanout;
use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
#[cfg(feature = "remote")]
use tokio::sync::OnceCell;
#[cfg(feature = "remote")]
use tokio::sync::Semaphore;
use tokio::sync::{Mutex, broadcast};

/// Lightweight facade replacing `Arc<QueryMTAgent>` for all consumers.
///
/// Holds shared config, the kameo session registry, and connection-level
/// mutable state. Not an actor — just a convenient bundle.
#[cfg(feature = "remote")]
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum CachedNodeEntry {
    Ready {
        info: crate::agent::remote::NodeInfo,
        expires_at: std::time::Instant,
    },
    Unreachable {
        expires_at: std::time::Instant,
    },
}

#[cfg(feature = "remote")]
#[derive(Debug)]
#[doc(hidden)]
pub struct RemoteNodeMetadataCache {
    pub by_label: parking_lot::RwLock<std::collections::HashMap<String, CachedNodeEntry>>,
    invalidation_task_started: AtomicBool,
}

#[cfg(feature = "remote")]
impl RemoteNodeMetadataCache {
    fn new() -> Self {
        Self {
            by_label: parking_lot::RwLock::new(std::collections::HashMap::new()),
            invalidation_task_started: AtomicBool::new(false),
        }
    }
}

/// The owner and the metadata an authorized live listing reported for a
/// session. The metadata only fills a first bookmark's empty fields.
#[cfg(feature = "remote")]
#[derive(Debug, Clone)]
pub(crate) struct ListedSessionOwner {
    pub(crate) node_id: String,
    pub(crate) cwd: Option<String>,
    pub(crate) title: Option<String>,
}

pub struct LocalAgentHandle {
    pub config: Arc<AgentConfig>,
    pub registry: Arc<Mutex<SessionRegistry>>,

    /// Session materializer for heavy async work (DB, MCP, actor spawn).
    /// Separates expensive operations from registry lock to keep control plane fast.
    pub session_materializer: Arc<SessionMaterializer>,

    // Connection-level mutable state
    pub client_state: Arc<StdMutex<Option<ClientState>>>,
    pub bridge: Arc<StdMutex<Option<ClientBridgeSender>>>,
    ext_notifications: broadcast::Sender<ExtNotification>,

    // Mutable default mode (UI "set agent mode" → affects new sessions)
    pub default_mode: StdMutex<AgentMode>,

    /// Default reasoning effort for new sessions. Lock-free via `ArcSwap`.
    /// `None` = use model heuristic defaults.
    pub default_reasoning_effort: ArcSwap<Option<ReasoningEffort>>,

    /// Handle to the active mesh runtime, set after remote mesh bootstrap succeeds.
    /// `None` in local-only mode. Wrapped in a `Mutex` for interior mutability
    /// so startup code can set it on the shared `Arc<LocalAgentHandle>`.
    #[cfg(feature = "remote")]
    pub mesh: StdMutex<Option<crate::agent::remote::MeshHandle>>,

    #[cfg(feature = "remote")]
    session_exports: Arc<ParkingMutex<crate::agent::session_registry::SessionExports>>,

    /// Keepalive refs for mesh-visible local actors so new scopes can re-register
    /// the existing node manager/provider host without respawning them.
    #[cfg(feature = "remote")]
    pub local_mesh_actor_refs: OnceCell<crate::agent::remote::LocalMeshActorRefs>,

    #[cfg(feature = "remote")]
    local_mesh_node_name: StdMutex<Option<String>>,

    /// The identity file the mesh is configured with (`None`: the default
    /// identity), known even while the mesh is off, so its saved state can
    /// be read from the file a start would use.
    #[cfg(feature = "remote")]
    mesh_identity_file: StdMutex<Option<std::path::PathBuf>>,

    #[cfg(feature = "remote")]
    pub remote_node_cache: Arc<RemoteNodeMetadataCache>,

    /// Recent owners observed in authorized live session listings. These are
    /// routing hints, not bookmarks or proof that the peer still grants access.
    #[cfg(feature = "remote")]
    pub(crate) listed_session_owners: moka::sync::Cache<String, ListedSessionOwner>,

    /// Per-session single-flight gates for the remote connection coordinator
    /// (`remote_connect`). Kept independent of the registry mutex so recovery
    /// never holds registry state across network work (plan §2).
    #[cfg(feature = "remote")]
    pub(crate) remote_connect_gates: remote_connect::RemoteConnectGateMap,
    #[cfg(feature = "remote")]
    pub(crate) remote_connect_cooldowns: remote_connect::RemoteConnectCooldownMap,
    /// Per-mesh single-flight gates for `join_mesh_invite`: a second join of
    /// the same mesh (a client retrying after its own timeout) waits for the
    /// first and then finds the mesh joined, instead of spending the invite
    /// again.
    #[cfg(feature = "remote")]
    pub(crate) mesh_join_gates: remote_connect::RemoteConnectGateMap,
    /// Whether the task that marks attachments unverified after a lost
    /// connection is running.
    #[cfg(feature = "remote")]
    pub(crate) attachment_watch_started: Arc<std::sync::atomic::AtomicBool>,

    /// Non-blocking model inventory with snapshot-based reads and background refresh.
    /// This is the canonical public API for model listing and cache management.
    pub model_inventory: crate::model_inventory::ModelInventory,

    /// The running recipe download, if any (one per agent).
    pub(crate) recipe_downloads: Arc<crate::agent::recipe_downloads::RecipeDownloads>,

    /// Shared OAuth service for all auth operations across UI and ACP transports.
    pub oauth_service: crate::auth::service::OAuthService,

    /// Optional profile runtime manager shared by UI and ACP extension transports.
    pub profiles: ProfileRuntimeSlot,

    /// Handle to the scheduler actor, set after `start_scheduler()` succeeds.
    /// `None` if scheduling is not enabled or lease was not acquired.
    pub scheduler_handle: SchedulerHandleSlot,

    /// The delegation service this handle owns when it is a runtime's root:
    /// the orchestrator and its listener task. Stopped by `shutdown()`.
    delegation_service: ParkingMutex<Option<DelegationService>>,

    /// Cancellable administration steps that run without a session actor (a
    /// handoff summary), reached by `session/cancel`.
    pub(crate) admin_cancels: admin_cancel::AdminCancels,

    /// Delegate sessions hosted here whose delegation is still verifying,
    /// summarizing or publishing in their checkout: reported busy, so no
    /// worktree operation unloads them or takes their checkout.
    pub(crate) delegation_holds: delegation_hold::DelegationHolds,

    /// Guard to ensure `shutdown()` only runs its body once.
    shutdown_done: AtomicBool,

    /// Watcher of the global slash command folder; ends with the handle.
    pub(crate) slash_global_watch: ParkingMutex<Option<crate::agent::slash_reload::AbortOnDrop>>,
}

/// A running delegation service: the orchestrator and the task that feeds it.
struct DelegationService {
    orchestrator: Arc<crate::delegation::DelegationOrchestrator>,
    listener: tokio::task::JoinHandle<()>,
}

impl Drop for DelegationService {
    fn drop(&mut self) {
        // A handle dropped without `shutdown()` must not leave the listener running.
        self.listener.abort();
    }
}

#[doc(hidden)]
pub type ProfileRuntime = Arc<dyn ProfileRuntimeHost>;
pub type ProfileRuntimeSlot = Arc<ArcSwap<Option<ProfileRuntime>>>;
pub(crate) type SchedulerHandleSlot = Arc<ParkingMutex<Option<crate::scheduler::SchedulerHandle>>>;
