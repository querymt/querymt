//! Remote node manager — handles session lifecycle requests from remote peers.
//!
//! `RemoteNodeManager` is a kameo actor that runs on every node in the mesh.
//! Remote peers send it messages to create, list, or destroy sessions on this
//! node. The local dashboard sends these messages to nodes it has discovered.
//!
//! The actor and its messages are only available with the `remote` feature.
//! The `RemoteSessionSnapshot` and `NodeInfo` data types are always available
//! for mesh/node-manager serialization, but ACP/UI should prefer shared control DTOs.

use crate::NodeId;
use serde::{Deserialize, Serialize};

/// Internal snapshot of a session available on a remote node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteSessionSnapshot {
    /// Session public ID (same format as local sessions)
    pub session_id: String,
    /// kameo ActorId of the SessionActor on the remote node (raw u64)
    pub actor_id: u64,
    /// Working directory on the remote machine (if set)
    pub cwd: Option<String>,
    /// Unix timestamp when the session was created
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: Option<i64>,
    /// Session title/name, if set
    pub title: Option<String>,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub profile_label: Option<String>,
    /// Human-readable label of the peer that owns this session
    pub peer_label: String,
    /// High-level runtime lifecycle state for UI summaries.
    pub runtime_state: Option<String>,
    #[serde(default)]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub fork_origin: Option<String>,
}

/// Paginated response for listing sessions on a remote node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListRemoteSessionsResponse {
    /// Sessions in the requested page.
    pub sessions: Vec<RemoteSessionSnapshot>,
    /// Offset for the next page; `None` when there are no more pages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u32>,
    /// Total sessions across all pages.
    pub total_count: u32,
}

/// An authoritative owner snapshot with persisted lifecycle state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteSessionLifecycleSnapshot {
    pub session: RemoteSessionSnapshot,
    pub lifecycle: querymt_agent_kernel::session::lifecycle::SessionLifecycle,
}

/// Lifecycle-filtered page returned by the authoritative remote owner.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListRemoteSessionsWithLifecycleResponse {
    pub sessions: Vec<RemoteSessionLifecycleSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u32>,
    pub total_count: u32,
}

/// Metadata about a remote node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeInfo {
    /// Stable mesh node identifier (PeerId-backed).
    pub node_id: NodeId,
    /// Human-readable hostname
    pub hostname: String,
    /// Node capabilities (e.g., "shell", "filesystem", "gpu")
    pub capabilities: Vec<String>,
    /// Number of active sessions, when disclosed by the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_sessions: Option<usize>,
}

// ── Remote-only actor and messages ────────────────────────────────────────────

pub use remote_impl::{
    AdmissionRejection, AdmissionRequest, AdmissionResponse, CreateRemoteDelegationSession,
    CreateRemoteSchedule, CreateRemoteScheduleResponse, CreateRemoteSession,
    CreateRemoteSessionResponse, CreateRemoteSessionWithProfile, DeleteRemoteSchedule,
    ForkRemoteSession, ForkRemoteSessionResponse, GetNodeInfo, GetRemoteDelegateModels,
    GetRemoteSessionLifecycle, GetRemoteSessionProfile, ListRemoteProfiles, ListRemoteSchedules,
    ListRemoteSchedulesResponse, ListRemoteSessions, ListRemoteSessionsWithLifecycle, OwnerRuntime,
    PauseRemoteSchedule, RemoteNodeManager, RemoteNodeManagerState, RemoteSessionProfile,
    ResumeRemoteSchedule, ResumeRemoteSession, SessionHandoff, SetRemoteDelegateModel,
    SetRemoteSessionLifecycle, StopRemoteSessionRuntime, TriggerRemoteSchedule,
};

#[cfg(any(test, feature = "test-support"))]
pub use remote_impl::TestPeer;

pub(crate) use remote_impl::{GetPeerSharing, PeerAccessInvalidated};

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use remote_impl::GetSessionGlance;

// The request of a session preview is public to the tests of other packages.
#[cfg(any(test, feature = "test-support"))]
pub use remote_impl::GetSessionGlance;

mod remote_impl {
    use super::{
        ListRemoteSessionsResponse, ListRemoteSessionsWithLifecycleResponse, NodeInfo,
        RemoteSessionLifecycleSnapshot, RemoteSessionSnapshot,
    };
    use crate::NodeId;
    use crate::handle::remote_mesh::RemoteMeshExt as _;
    use crate::mesh::MeshHandle;
    use crate::peer_turn::PeerTurn;
    use crate::session_gateway::GatewaySlot;
    use futures_util::FutureExt;
    use kameo::Actor;
    use kameo::message::{Context, Message};
    use querymt_agent_kernel::agent::agent_config::KernelContext;
    use querymt_agent_kernel::agent::session_actor::{SessionActor, TurnAuthority};
    use querymt_agent_kernel::agent::session_registry::SessionRegistry;
    use querymt_agent_kernel::error::AgentError;
    use querymt_agent_kernel::extension::TurnPrincipal as _;
    use querymt_agent_kernel::session::domain_schedule::{
        Schedule, ScheduleExecutionLimits, ScheduleTrigger,
    };
    use querymt_remote::mesh_ingress::{InboundAccess, InboundRouter, PeerRequest};
    use serde::{Deserialize, Serialize};

    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Weak};
    use tokio::sync::Mutex;

    // ── Messages ──────────────────────────────────────────────────────────────

    #[derive(Serialize, Deserialize)]
    pub(crate) struct GetPeerSharing;

    impl kameo::remote::RemoteMessage<GetPeerSharing> for RemoteNodeManager {
        const REMOTE_ID: &'static str = "querymt::GetPeerSharing.v1";
    }

    #[derive(Debug, Clone, Copy, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub(crate) enum PeerAccessInvalidated {
        Policy,
        Quota,
        Catalog,
        Availability,
    }

    impl PeerAccessInvalidated {
        pub(crate) const fn as_str(self) -> &'static str {
            match self {
                Self::Policy => "policy",
                Self::Quota => "quota",
                Self::Catalog => "catalog",
                Self::Availability => "availability",
            }
        }
    }

    impl kameo::remote::RemoteMessage<PeerAccessInvalidated> for RemoteNodeManager {
        const REMOTE_ID: &'static str = "querymt::PeerAccessInvalidated.v1";
    }

    /// Create a new session on this node.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CreateRemoteSession {
        /// Working directory on the remote machine (optional; string for cross-OS)
        pub cwd: Option<String>,
    }

    /// Create a session that a delegation opens on this node. The owner
    /// records it with fork origin `delegation`, so it is never listed as a
    /// user session. A separate message, because an older owner must reject
    /// it instead of silently creating an ordinary root session.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CreateRemoteDelegationSession {
        pub cwd: Option<String>,
    }

    /// An older owner must not silently ignore an explicit profile selection.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CreateRemoteSessionWithProfile {
        pub cwd: Option<String>,
        pub profile_id: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ListRemoteProfiles;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct GetRemoteDelegateModels(
        pub querymt_agent_kernel::control::delegate_models::DelegateModelsRequest,
    );

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SetRemoteDelegateModel(
        pub querymt_agent_kernel::control::delegate_models::SetDelegateModelRequest,
    );

    /// Wire-safe handoff returned from remote create/fork lifecycle RPCs.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub enum SessionHandoff {
        /// Immediate direct capability for the newly materialized session.
        DirectRemote {
            session_ref: kameo::actor::RemoteActorRef<crate::session_gateway::SessionGateway>,
        },
        /// No direct capability was available, but the caller can attach via lookup.
        LookupOnly,
        /// The session was created, but this environment cannot provide any remote attach path.
        NoAttachPath,
    }

    impl SessionHandoff {
        pub fn direct(
            session_ref: kameo::actor::RemoteActorRef<crate::session_gateway::SessionGateway>,
        ) -> Self {
            Self::DirectRemote { session_ref }
        }

        pub fn lookup_only() -> Self {
            Self::LookupOnly
        }

        pub fn no_attach_path() -> Self {
            Self::NoAttachPath
        }
    }

    /// Response from `CreateRemoteSession`.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CreateRemoteSessionResponse {
        /// The new session's public ID.
        pub session_id: String,
        /// Wire-safe handoff for immediate attach or lookup fallback.
        pub handoff: SessionHandoff,
        /// Working directory on the remote machine, if known.
        pub cwd: Option<String>,
        /// Session title/name, if known.
        pub title: Option<String>,
        /// Unix timestamp when the session was created.
        pub created_at: i64,
    }

    /// Fork an existing session on this node.
    ///
    /// The target is resolved on this node by the same rule as a local
    /// `session/fork` (cursor, then message id, then the last message), and an
    /// explicit target must belong to the source session.
    ///
    /// Wire compatibility: `message_id` used to be a required `String`, and
    /// messages travel as named msgpack. A request with `message_id: Some(..)`
    /// and no cursor reads the same on an older owner. A request with a
    /// cursor, or with no target at all, carries `message_id: nil`, which an
    /// older owner cannot decode, so it fails instead of forking elsewhere.
    /// The cursor field itself is omitted when absent.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ForkRemoteSession {
        pub source_session_id: String,
        /// Message to fork after. `None` (or an empty ID, as older viewers
        /// send) forks at the last message.
        #[serde(default)]
        pub message_id: Option<String>,
        /// Session cursor to fork at; wins over `message_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cursor_id: Option<String>,
    }

    /// Response from `ForkRemoteSession`.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ForkRemoteSessionResponse {
        pub session_id: String,
        pub handoff: SessionHandoff,
        pub cwd: Option<String>,
        pub title: Option<String>,
        pub created_at: i64,
    }

    /// Display identity from the owning node's profile catalog.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct RemoteSessionProfile {
        pub profile_id: String,
        pub profile_label: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct GetRemoteSessionProfile {
        pub session_id: String,
    }

    /// List sessions active on this node, with pagination.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ListRemoteSessions {
        /// Number of sessions to skip (default 0).
        #[serde(default)]
        pub offset: Option<u32>,
        /// Maximum sessions to return (default 20, clamped to 1..100).
        #[serde(default)]
        pub limit: Option<u32>,
    }

    /// List lifecycle-aware sessions after applying owner-side filters.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ListRemoteSessionsWithLifecycle {
        #[serde(default)]
        pub offset: Option<u32>,
        #[serde(default)]
        pub limit: Option<u32>,
        #[serde(default)]
        pub cwd: Option<String>,
        #[serde(default)]
        pub scope: querymt_agent_kernel::session::projection::SessionScope,
        #[serde(default)]
        pub lifecycle: querymt_agent_kernel::session::lifecycle::SessionLifecycleFilter,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct GetRemoteSessionLifecycle {
        pub session_id: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct GetSessionGlance {
        pub session_id: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct SetRemoteSessionLifecycle {
        pub session_id: String,
        pub patch: querymt_agent_kernel::session::lifecycle::SessionLifecyclePatch,
    }

    /// Create a new schedule owned by this node.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CreateRemoteSchedule {
        pub session_id: String,
        pub prompt: String,
        pub trigger: ScheduleTrigger,
        #[serde(default)]
        pub max_steps: Option<u32>,
        #[serde(default)]
        pub max_cost_usd: Option<f64>,
        #[serde(default)]
        pub max_runs: Option<u32>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CreateRemoteScheduleResponse {
        pub schedule_public_id: String,
    }

    struct PeerNodeRequest<M> {
        request: M,
        authority: Arc<PeerTurn>,
    }

    /// A peer's turn authority over a grant store, and the node manager
    /// requests that peer sends. For tests in other packages (feature
    /// `test-support`): `PeerTurn` and `PeerNodeRequest` stay crate-private.
    #[cfg(any(test, feature = "test-support"))]
    pub struct TestPeer(Arc<PeerTurn>);

    #[cfg(any(test, feature = "test-support"))]
    impl TestPeer {
        /// The peer `key` admitted with `pinned`, whose live grant is read
        /// from `store`.
        #[must_use]
        pub fn new(
            key: querymt_remote::peer_access::PeerGrantKey,
            pinned: querymt_remote::peer_access::PeerGrant,
            store: Arc<dyn querymt_remote::peer_access::GrantStore>,
        ) -> Self {
            Self(PeerTurn::test_peer(key, pinned, store))
        }

        /// The origin of the schedules this peer creates.
        #[must_use]
        pub fn schedule_origin(
            &self,
        ) -> querymt_agent_kernel::session::domain_schedule::ScheduleOrigin {
            self.0.schedule_origin()
        }

        /// Sends `manager` this peer's request to create a schedule.
        ///
        /// # Errors
        ///
        /// The error of the request, as text.
        pub async fn create_schedule(
            &self,
            manager: &kameo::actor::ActorRef<RemoteNodeManager>,
            request: CreateRemoteSchedule,
        ) -> Result<CreateRemoteScheduleResponse, String> {
            manager
                .ask(PeerNodeRequest {
                    authority: self.0.clone(),
                    request,
                })
                .await
                .map_err(|error| error.to_string())
        }

        /// Sends `manager` this peer's request to pause a schedule.
        ///
        /// # Errors
        ///
        /// The error of the request, as text.
        pub async fn pause_schedule(
            &self,
            manager: &kameo::actor::ActorRef<RemoteNodeManager>,
            request: PauseRemoteSchedule,
        ) -> Result<(), String> {
            manager
                .ask(PeerNodeRequest {
                    authority: self.0.clone(),
                    request,
                })
                .await
                .map(|_| ())
                .map_err(|error| error.to_string())
        }
    }

    /// List schedules owned by this node, optionally filtered by session.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ListRemoteSchedules {
        #[serde(default)]
        pub session_id: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ListRemoteSchedulesResponse {
        pub schedules: Vec<Schedule>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PauseRemoteSchedule {
        pub schedule_public_id: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ResumeRemoteSchedule {
        pub schedule_public_id: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct TriggerRemoteSchedule {
        pub schedule_public_id: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct DeleteRemoteSchedule {
        pub schedule_public_id: String,
    }

    use querymt_agent_kernel::extension::{ScheduleAction, ScheduleControl};

    trait RemoteScheduleAction: Send + 'static {
        const ACTION: ScheduleAction;
        fn schedule_id(&self) -> &str;
    }

    macro_rules! remote_schedule_action {
        ($message:ty, $action:ident) => {
            impl RemoteScheduleAction for $message {
                const ACTION: ScheduleAction = ScheduleAction::$action;
                fn schedule_id(&self) -> &str {
                    &self.schedule_public_id
                }
            }
        };
    }

    remote_schedule_action!(PauseRemoteSchedule, Pause);
    remote_schedule_action!(ResumeRemoteSchedule, Resume);
    remote_schedule_action!(TriggerRemoteSchedule, Trigger);
    remote_schedule_action!(DeleteRemoteSchedule, Delete);

    /// Shut down the live runtime actor for a session on this node.
    ///
    /// This removes the session actor from the in-memory registry and
    /// deregisters it from the mesh DHT, but **does not** delete the
    /// persisted session history from SQLite. The session can later be
    /// re-materialized via `ResumeRemoteSession`.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct StopRemoteSessionRuntime {
        pub session_id: String,
    }

    /// Re-materialize a persisted session on this node.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ResumeRemoteSession {
        pub session_id: String,
    }

    /// Get metadata about this node.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct GetNodeInfo;

    /// Admission request sent by a joining peer immediately after connection.
    ///
    /// Two variants:
    /// - `Invite` — first join: presents the `invite_id` from the signed grant.
    ///   The host calls `InviteStore::admit_peer`, consumes one use, and returns
    ///   a signed `MembershipToken`.
    /// - `Token` — reconnect: presents a previously-issued `MembershipToken`.
    ///   Any mesh node can verify this — no invite store access required.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub enum AdmissionRequest {
        /// First join via an invite grant.
        Invite {
            /// The `invite_id` field from the `SignedInviteGrant`.
            invite_id: String,
            /// Optional human-readable mesh name from the invite grant.
            mesh_name: Option<String>,
            /// The joiner's PeerId, which must match the authenticated caller on guarded ingress.
            peer_id: String,
        },
        /// Reconnect using a previously issued membership token.
        Token {
            membership_token: crate::invite::MembershipToken,
            /// The reconnecting peer's PeerId — must match `membership_token.peer_id`.
            peer_id: String,
        },
    }

    /// Why a host refused an `AdmissionRequest`. Travels in the error arm of the
    /// reply, so it must stay serializable.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
    pub enum AdmissionRejection {
        #[error("host has no mesh handle")]
        NoMeshHandle,
        #[error("host has no invite store")]
        NoInviteStore,
        #[error("invalid peer id")]
        InvalidPeerId,
        #[error("peer_id does not match the authenticated caller or membership token")]
        PeerIdMismatch,
        #[error("host is not a member of this mesh")]
        NotAMember,
        /// The invite or membership token failed verification.
        #[error("{0}")]
        Denied(String),
    }

    /// Response to an `AdmissionRequest`.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub enum AdmissionResponse {
        /// First join succeeded — here is the membership token for future reconnects.
        Admitted {
            membership_token: crate::invite::MembershipToken,
            /// `PeerId` strings of all currently connected mesh peers (excluding
            /// the joiner).  The joiner should dial each of these to form a full
            /// mesh instead of staying in a star topology with only the inviter.
            existing_peers: Vec<String>,
        },
        /// Reconnect accepted — token is still valid.
        Readmitted {
            /// `PeerId` strings of all currently connected mesh peers.
            existing_peers: Vec<String>,
        },
        /// Admission denied.
        Rejected { reason: String },
    }

    // ── Shared State ──────────────────────────────────────────────────────────

    /// Shared mutable state for `RemoteNodeManager` that can be safely accessed
    /// from delegated (spawned) tasks.
    ///
    /// This state is separated from the actor itself to enable the DelegatedReply
    /// Type alias for session metadata storage.
    /// Maps session_id to (created_at_timestamp, optional_cwd).
    pub(crate) type SessionMetaMap = Arc<Mutex<HashMap<String, (i64, Option<String>)>>>;

    /// pattern: heavyweight operations (create/resume/fork) spawn background tasks
    /// that capture cheap clones of this shared state, keeping the actor mailbox
    /// responsive for lightweight control-plane messages (GetNodeInfo and schedule/session RPCs).
    #[derive(Clone)]
    pub struct RemoteNodeManagerState {
        /// Configuration and provider access.
        pub config: Arc<KernelContext>,
        /// The runtime's `SessionHost` list: says which runtime owns a session.
        pub(crate) session_hosts: Arc<[Arc<dyn querymt_agent_kernel::extension::SessionHost>]>,
        /// The runtime's `ProfileHost` port (what its profiles answer), if it has one.
        pub(crate) profile_host: Option<Arc<dyn querymt_agent_kernel::extension::ProfileHost>>,
        /// The runtime this node manager answers for, which serves the
        /// delegate-model requests of peers through its method table.
        pub(crate) runtime: OwnerRuntime,
        /// Local session registry — we manage sessions via this.
        pub registry: Arc<Mutex<SessionRegistry>>,
        /// Session materializer for heavy async work (DB, MCP, actor spawn).
        /// Separates expensive operations from registry lock to keep control plane fast.
        pub session_materializer:
            Arc<querymt_agent_kernel::agent::session_materializer::SessionMaterializer>,
        /// Tracks created_at timestamps and cwds per session_id.
        pub session_meta: SessionMetaMap,
        /// Mesh handle for DHT registration of newly created sessions.
        pub mesh: Option<MeshHandle>,
        /// Per-session async locks preventing concurrent materialization of the
        /// same `session_id`.  Different sessions are independent.
        materialization_locks: Arc<MaterializationLocks>,
        /// The scheduler extension's port: schedule changes, and the lazy start
        /// of the scheduler, are its business. `None` when no extension
        /// provides it.
        pub schedules: Option<Arc<dyn ScheduleControl>>,
    }

    // ── Actor ─────────────────────────────────────────────────────────────────

    /// Per-node actor that manages session lifecycle for remote peers.
    ///
    /// Every node in the mesh runs one `RemoteNodeManager`. Remote peers send
    /// it `CreateRemoteSession` / `ListRemoteSessions` / etc. to interact with
    /// sessions on this machine.
    ///
    /// Heavy operations (create/resume/fork) use the DelegatedReply pattern:
    /// they spawn background tasks that capture cheap clones of `shared_state`,
    /// keeping the actor mailbox responsive for lightweight control-plane messages.
    #[derive(Actor)]
    pub struct RemoteNodeManager {
        /// Shared state accessible from spawned tasks.
        shared_state: RemoteNodeManagerState,
        /// Optional fixed node name returned by `GetNodeInfo`.
        ///
        /// When `Some`, `GetNodeInfo` returns this value directly as `hostname`
        /// instead of calling `get_hostname()`. Useful in tests (deterministic,
        /// parallel-safe) and in future config-driven deployments where the
        /// operator wants a stable name independent of the OS hostname.
        node_name: Option<String>,
    }

    impl RemoteNodeManager {
        /// Create a new `RemoteNodeManager`.
        pub fn new(
            config: Arc<KernelContext>,
            registry: Arc<Mutex<SessionRegistry>>,
            session_materializer: Arc<
                querymt_agent_kernel::agent::session_materializer::SessionMaterializer,
            >,
            mesh: Option<MeshHandle>,
            schedules: Option<Arc<dyn ScheduleControl>>,
        ) -> Self {
            let shared_state = RemoteNodeManagerState {
                config,
                session_hosts: Arc::from(Vec::new()),
                profile_host: None,
                runtime: OwnerRuntime::default(),
                registry,
                session_materializer,
                session_meta: Arc::new(Mutex::new(HashMap::new())),
                mesh,
                materialization_locks: Default::default(),
                schedules,
            };

            Self {
                shared_state,
                node_name: None,
            }
        }

        /// Resolve the runtime that owns a session through the runtime's
        /// `SessionHost` list (`handle.ports().session_hosts()`).
        #[must_use]
        pub fn with_session_hosts(
            mut self,
            hosts: impl Into<Arc<[Arc<dyn querymt_agent_kernel::extension::SessionHost>]>>,
        ) -> Self {
            self.shared_state.session_hosts = hosts.into();
            self
        }

        /// The runtime this node manager answers for, shared with the mesh
        /// extension that sets it when the runtime's extensions start.
        #[must_use]
        pub fn with_runtime(mut self, runtime: OwnerRuntime) -> Self {
            self.shared_state.runtime = runtime;
            self
        }

        /// What the runtime's profiles answer: the port
        /// (`handle.ports().profile_host()`), read per call, so a runtime
        /// without a profile manager answers as one without profiles.
        #[must_use]
        pub fn with_profile_host(
            mut self,
            host: Option<Arc<dyn querymt_agent_kernel::extension::ProfileHost>>,
        ) -> Self {
            self.shared_state.profile_host = host;
            self
        }

        /// Override the name returned by `GetNodeInfo` instead of reading the OS hostname.
        pub fn with_node_name(mut self, name: String) -> Self {
            self.node_name = Some(name);
            self
        }

        pub(crate) fn register_guarded_discovery(
            router: &InboundRouter,
            store: Arc<dyn querymt_remote::peer_access::GrantStore>,
            actor: &kameo::actor::ActorRef<Self>,
        ) {
            use crate::remote_actor_impl::{READ, route_direct, route_read};

            Self::register_admission(router, actor);
            macro_rules! peer {
                ($($message:ty),+ $(,)?) => {
                    $(Self::route_peer::<$message>(router, &store, actor);)+
                };
            }
            peer!(
                CreateRemoteSchedule,
                ListRemoteSchedules,
                PauseRemoteSchedule,
                ResumeRemoteSchedule,
                TriggerRemoteSchedule,
                DeleteRemoteSchedule,
                ResumeRemoteSession,
                CreateRemoteSession,
                CreateRemoteSessionWithProfile,
                ForkRemoteSession,
                SetRemoteSessionLifecycle,
                StopRemoteSessionRuntime,
            );
            route_read::<_, GetRemoteSessionProfile>(router, actor);
            route_read::<_, ListRemoteSessions>(router, actor);
            route_read::<_, ListRemoteSessionsWithLifecycle>(router, actor);
            route_read::<_, GetRemoteSessionLifecycle>(router, actor);
            route_read::<_, GetSessionGlance>(router, actor);
            route_read::<_, ListRemoteProfiles>(router, actor);
            route_read::<_, GetRemoteDelegateModels>(router, actor);
            // Delegation and delegate-model assignment act with the owner's tools
            // and models, beyond what a session grant bounds.
            route_direct::<_, CreateRemoteDelegationSession>(
                router,
                actor,
                InboundAccess::Full,
                READ,
            );
            route_direct::<_, SetRemoteDelegateModel>(router, actor, InboundAccess::Full, READ);
            Self::register_node_info(router, store, actor);
        }

        /// Route a session-grant operation whose handler re-checks the
        /// authenticated peer before its side effect.
        fn route_peer<M>(
            router: &InboundRouter,
            store: &Arc<dyn querymt_remote::peer_access::GrantStore>,
            actor: &kameo::actor::ActorRef<Self>,
        ) where
            Self: kameo::remote::RemoteMessage<M> + Message<PeerNodeRequest<M>>,
            <Self as Message<PeerNodeRequest<M>>>::Reply:
                kameo::reply::Reply<Error = AgentError, Ok: Serialize + Send>,
            M: serde::de::DeserializeOwned + Send + 'static,
        {
            let store = store.clone();
            crate::remote_actor_impl::route::<Self, M, _, _>(
                router,
                actor,
                InboundAccess::Sessions,
                crate::remote_actor_impl::NODE_MUTATION,
                move |origin, request| {
                    let authority = Arc::new(PeerTurn::from_request(&origin, store.clone())?);
                    Ok(PeerNodeRequest { request, authority })
                },
            );
        }

        /// Node identity is public; its capabilities and session count are
        /// trimmed to what the caller's grant allows.
        fn register_node_info(
            router: &InboundRouter,
            store: Arc<dyn querymt_remote::peer_access::GrantStore>,
            actor: &kameo::actor::ActorRef<Self>,
        ) {
            use querymt_remote::peer_access::PeerGrant;

            let weak = actor.downgrade();
            let describe = move |origin: PeerRequest, msg: GetNodeInfo| {
                let weak = weak.clone();
                let store = store.clone();
                async move {
                    let mut info = crate::remote_actor_impl::ask_local(
                        &weak,
                        msg,
                        crate::remote_actor_impl::READ,
                    )
                    .await?;
                    let grant = store
                        .grant(origin.key())
                        .await
                        .map_or(PeerGrant::None, |state| state.grant);
                    info.capabilities.retain(|name| match name.as_str() {
                        "shell" => grant.allows_shell(),
                        "filesystem" => grant.allows_filesystem(),
                        _ => false,
                    });
                    if !grant.allows_sessions() {
                        info.active_sessions = None;
                    }
                    Ok::<_, AgentError>(info)
                }
            };
            router.register::<Self, GetNodeInfo, _, _, _, _>(
                actor.id(),
                InboundAccess::Identity,
                describe,
            );
        }

        fn register_admission(router: &InboundRouter, actor: &kameo::actor::ActorRef<Self>) {
            let weak = actor.downgrade();
            let admit = move |origin: PeerRequest, msg: AdmissionRequest| {
                let weak = weak.clone();
                async move {
                    let claimed = match &msg {
                        AdmissionRequest::Invite { peer_id, .. }
                        | AdmissionRequest::Token { peer_id, .. } => peer_id,
                    };
                    if origin.key().peer.to_string() != *claimed {
                        return Err(AdmissionRejection::PeerIdMismatch);
                    }
                    let actor = weak.upgrade().ok_or(AdmissionRejection::NoMeshHandle)?;
                    actor.ask(msg).await.map_err(|error| match error {
                        kameo::error::SendError::HandlerError(rejection) => rejection,
                        _ => AdmissionRejection::NoMeshHandle,
                    })
                }
            };
            router.register::<Self, AdmissionRequest, _, _, _, _>(
                actor.id(),
                InboundAccess::Identity,
                admit,
            );
        }
    }

    /// The error a `SessionHost` reports for a session it claims and cannot
    /// serve, as an internal error with one line of text: the host's message
    /// (`data.message` where it gives one), not the pretty-printed ACP data.
    fn host_error(error: &querymt_agent_core::protocol::Error) -> AgentError {
        let message = error
            .data
            .as_ref()
            .and_then(|data| data.get("message"))
            .and_then(serde_json::Value::as_str)
            .map_or_else(|| error.message.clone(), str::to_owned);
        AgentError::Internal(message)
    }

    #[cfg(test)]
    #[test]
    fn host_error_keeps_one_line_of_the_hosts_message() {
        let error = querymt_agent_core::protocol::Error::internal_error().data(serde_json::json!({
            "message": "Failed to load profile 'alpha': not found",
            "profileId": "alpha",
        }));
        assert!(matches!(
            host_error(&error),
            AgentError::Internal(text) if text == "Failed to load profile 'alpha': not found"
        ));
        let bare = querymt_agent_core::protocol::Error::invalid_params();
        assert!(matches!(
            host_error(&bare),
            AgentError::Internal(text) if text == bare.message
        ));
    }

    /// The runtime a node manager answers for: set when the runtime's
    /// extensions start (`Mesh::start`), read when a peer asks. Weak, so the
    /// node manager does not keep the runtime alive.
    #[derive(Clone, Default)]
    pub struct OwnerRuntime(
        pub(crate)  Arc<
            std::sync::Mutex<Option<std::sync::Weak<querymt_agent_kernel::agent::AgentRuntime>>>,
        >,
    );

    impl OwnerRuntime {
        /// Sets the runtime.
        pub fn set(&self, runtime: std::sync::Weak<querymt_agent_kernel::agent::AgentRuntime>) {
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(runtime);
        }

        /// Forgets the runtime.
        pub fn clear(&self) {
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }

        fn get(&self) -> Option<Arc<querymt_agent_kernel::agent::AgentRuntime>> {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(std::sync::Weak::upgrade)
        }

        /// Asks the runtime's method table `method` as a peer's request: the
        /// runtime answers from its own state and passes nothing on. `absent`
        /// is the answer when the runtime has no profiles (`configured` is
        /// false: the answer before the route, whatever the ids) or no runtime
        /// is set (or it is gone).
        async fn ask<Q: Serialize, A: serde::de::DeserializeOwned>(
            &self,
            configured: bool,
            method: &str,
            request: &Q,
            absent: agent_client_protocol::Error,
        ) -> Result<A, agent_client_protocol::Error> {
            let Some(runtime) = self.get().filter(|_| configured) else {
                return Err(absent);
            };
            let params = serde_json::value::to_raw_value(request).map_err(|error| {
                agent_client_protocol::Error::internal_error().data(error.to_string())
            })?;
            let mut extras = querymt_agent_core::type_map::TypeMap::new();
            extras.insert(querymt_agent_kernel::extension::NoForward);
            let value = runtime
                .call_extension_method(method, &params, &extras)
                .await?;
            serde_json::from_value(value).map_err(|error| {
                agent_client_protocol::Error::internal_error().data(error.to_string())
            })
        }
    }

    impl RemoteNodeManagerState {
        /// The runtime's `ProfileHost` port while a profile manager is set
        /// (`None` without profiles). The port is the one way the node
        /// manager asks about profiles: no profile host is named here.
        pub(crate) fn profile_host(
            &self,
        ) -> Option<Arc<dyn querymt_agent_kernel::extension::ProfileHost>> {
            self.profile_host
                .as_ref()
                .filter(|host| host.configured())
                .cloned()
        }

        /// Resolve display metadata only when the owner's live catalog contains the binding.
        async fn session_profile(&self, session_id: &str) -> Option<RemoteSessionProfile> {
            let profiles = self.profile_host()?;
            let binding = self
                .config
                .provider
                .history_store()
                .get_session_runtime_binding(session_id)
                .await
                .ok()??;
            let profile_label = profiles
                .list_profiles()
                .await
                .ok()?
                .into_iter()
                .find(|profile| profile.id == binding.profile_id)?
                .name;
            Some(RemoteSessionProfile {
                profile_id: binding.profile_id,
                profile_label,
            })
        }

        async fn bound_session_runtime(
            &self,
            session_id: &str,
        ) -> Result<
            Option<(
                Arc<Mutex<SessionRegistry>>,
                Arc<querymt_agent_kernel::agent::session_materializer::SessionMaterializer>,
            )>,
            AgentError,
        > {
            let mut owner = None;
            for host in self.session_hosts.iter() {
                if let Some(hosted) = host
                    .resolve(session_id)
                    .await
                    .map_err(|error| host_error(&error))?
                {
                    owner = Some(hosted.runtime);
                    break;
                }
            }
            let Some(handle) = owner else {
                return Ok(None);
            };
            let local = &*handle;
            if local.mesh().is_none()
                && let Some(mesh) = &self.mesh
            {
                local.set_mesh(mesh.clone());
            }
            Ok(Some((
                local.registry.clone(),
                local.session_materializer.clone(),
            )))
        }

        async fn session_registry(
            &self,
            session_id: &str,
        ) -> Result<Arc<Mutex<SessionRegistry>>, AgentError> {
            Ok(self
                .bound_session_runtime(session_id)
                .await?
                .map(|(registry, _)| registry)
                .unwrap_or_else(|| self.registry.clone()))
        }

        /// Listing observes existing actors without constructing a profile runtime.
        async fn live_session(
            &self,
            session_id: &str,
        ) -> Option<std::sync::Arc<dyn querymt_agent_kernel::extension::SessionEndpoint>> {
            for host in self.session_hosts.iter() {
                if let Some(hosted) = host.resolve_loaded(session_id).await {
                    return hosted
                        .runtime
                        .registry
                        .lock()
                        .await
                        .get(session_id)
                        .cloned();
                }
            }
            self.registry.lock().await.get(session_id).cloned()
        }

        fn scheduler_unavailable_error() -> AgentError {
            AgentError::Internal("scheduler unavailable".to_string())
        }

        fn schedule_control(&self) -> Result<&Arc<dyn ScheduleControl>, AgentError> {
            self.schedules
                .as_ref()
                .ok_or_else(Self::scheduler_unavailable_error)
        }

        async fn create_schedule(
            &self,
            request: CreateRemoteSchedule,
            origin: Arc<PeerTurn>,
        ) -> Result<CreateRemoteScheduleResponse, AgentError> {
            use querymt_agent_kernel::session::domain::{Task, TaskKind, TaskStatus};
            let CreateRemoteSchedule {
                session_id: session_public_id,
                prompt,
                trigger,
                max_steps,
                max_cost_usd,
                max_runs,
            } = request;
            origin.check_mutation().await?;

            let store = self.config.provider.history_store();
            let session = store
                .get_session(&session_public_id)
                .await
                .map_err(|e| AgentError::Internal(e.to_string()))?
                .ok_or_else(|| AgentError::SessionNotFound {
                    session_id: session_public_id.clone(),
                })?;

            let schedules = self.schedule_control()?;
            if !schedules.available().await {
                return Err(Self::scheduler_unavailable_error());
            }

            let now = time::OffsetDateTime::now_utc();
            let task = Task {
                id: 0,
                public_id: String::new(),
                session_id: session.id,
                kind: TaskKind::Recurring,
                status: TaskStatus::Active,
                expected_deliverable: Some(prompt),
                acceptance_criteria: None,
                revision: 1,
                creation_key: None,
                completion_evidence: None,
                completed_at: None,
                created_at: now,
                updated_at: now,
            };
            origin.check_mutation().await?;
            let task = store
                .create_task(task)
                .await
                .map_err(|e| AgentError::Internal(e.to_string()))?;

            let mut schedule = Schedule::new(task.public_id.clone(), session_public_id, trigger);
            schedule.task_id = task.id;
            schedule.session_id = session.id;
            schedule.config.origin = origin.schedule_origin();

            if max_runs.is_some() {
                schedule.config.max_runs = max_runs;
            }
            if max_steps.is_some() || max_cost_usd.is_some() {
                schedule.config.execution_limits = Some(ScheduleExecutionLimits {
                    max_steps,
                    max_cost_usd,
                });
            }

            let schedule_public_id = schedule.public_id.clone();
            match schedules.add(origin, schedule).await {
                Ok(()) => Ok(CreateRemoteScheduleResponse { schedule_public_id }),
                Err(error) => {
                    let cleanup_suffix = match store.delete_task(&task.public_id).await {
                        Ok(()) => String::new(),
                        Err(cleanup_err) => format!(
                            "; cleanup failed for task {}: {}",
                            task.public_id, cleanup_err
                        ),
                    };

                    if cleanup_suffix.is_empty() {
                        Err(error)
                    } else {
                        Err(AgentError::Internal(format!("{error}{cleanup_suffix}")))
                    }
                }
            }
        }

        async fn list_schedules(
            &self,
            session_public_id: Option<&str>,
        ) -> Result<Vec<Schedule>, AgentError> {
            match &self.schedules {
                Some(schedules) => schedules.list(session_public_id).await,
                None => Ok(vec![]),
            }
        }

        /// Build a `SessionHandoff` from an already-registered local session:
        /// the reference handed to the peer is the session's gateway
        /// (design D8, G1 and G11).
        async fn handoff_for_local_actor(
            &self,
            registry: &Arc<Mutex<SessionRegistry>>,
            session_id: &str,
            actor_ref: kameo::actor::ActorRef<SessionActor>,
        ) -> SessionHandoff {
            let actor_id_raw = actor_ref.id().sequence_id();
            log::info!(
                "RemoteNodeManager: reusing already-materialized session {} (actor_id={})",
                session_id,
                actor_id_raw,
            );

            if self.mesh.is_none() {
                log::warn!(
                    "RemoteNodeManager: direct remote export unavailable for existing session {} and no mesh is active; returning no-attach-path handoff",
                    session_id
                );
                return SessionHandoff::no_attach_path();
            }

            let gateway = registry
                .lock()
                .await
                .get(session_id)
                .and_then(|session| session.local())
                .and_then(|session| session.ext::<GatewaySlot>())
                .and_then(|slot| slot.get());
            let Some(gateway) = gateway else {
                log::warn!(
                    "RemoteNodeManager: direct remote export unavailable for existing session {}; returning lookup-only handoff",
                    session_id
                );
                return SessionHandoff::lookup_only();
            };
            match std::panic::AssertUnwindSafe(async { gateway.into_remote_ref().await })
                .catch_unwind()
                .await
            {
                Ok(remote_ref) => SessionHandoff::direct(remote_ref),
                Err(_) => {
                    log::warn!(
                        "RemoteNodeManager: direct remote export unavailable for existing session {}; returning lookup-only handoff",
                        session_id
                    );
                    SessionHandoff::lookup_only()
                }
            }
        }

        /// Materialize a remote session from a spawned task.
        ///
        /// This method is called from background tasks spawned by DelegatedReply
        /// handlers. It uses the shared state to perform the heavy materialization
        /// work without blocking the actor mailbox.
        ///
        /// Uses the 3-phase pattern:
        /// 1. Prepare (NO lock): DB creation, MCP init, actor spawn
        /// 2. Register (lock held): Insert into in-memory maps (microseconds)
        /// 3. Finalize (NO lock): DHT registration, event emission
        #[expect(clippy::large_futures, reason = "baseline debt; split, do not copy")]
        async fn materialize_remote_session(
            &self,
            session_id: String,
            cwd_path: Option<PathBuf>,
            cwd: Option<String>,
            title: Option<String>,
            created_at: i64,
            peer: Option<&PeerTurn>,
        ) -> Result<SessionHandoff, AgentError> {
            // ── Per-session single-flight lock ──────────────────────────────
            // Prevents two concurrent callers from materializing the same
            // session_id into separate SessionActor instances.  Different
            // session IDs proceed independently.
            let session_lock = MaterializationTicket::new(&self.materialization_locks, &session_id);
            let _guard = session_lock.lock.lock().await;

            let (registry, materializer) = self
                .bound_session_runtime(&session_id)
                .await?
                .unwrap_or_else(|| (self.registry.clone(), self.session_materializer.clone()));

            // ── Idempotency check ───────────────────────────────────────────
            // After acquiring the per-session lock, check whether another
            // caller already materialized this session.
            if let Some(existing) =
                querymt_agent_kernel::agent::session_registry::live_session(&registry, &session_id)
                    .await
                    .and_then(|session| session.local().map(|local| local.actor().clone()))
            {
                return Ok(self
                    .handoff_for_local_actor(&registry, &session_id, existing)
                    .await);
            }

            let restricted = match peer {
                Some(peer) => peer.grant().await? != querymt_remote::peer_access::PeerGrant::Full,
                None => false,
            };
            if restricted && !materializer.supports_restricted_cold_resume() {
                return Err(AgentError::MeshAccessDenied);
            }

            // ── Phase 1: Prepare (NO lock held) ─────────────────────────────
            // Initialize MCP, spawn actor for EXISTING session.
            // This is the heavy work that should NOT hold the registry lock.
            let req = querymt_agent_core::protocol::LoadSessionRequest::new(
                querymt_agent_core::protocol::SessionId::from(session_id.clone()),
                cwd_path.clone().unwrap_or_default(),
            );

            let (prepared, actor_ref) = match materializer
                .prepare_peer_load_session(req, &registry)
                .await
                .map_err(|e| AgentError::Internal(e.to_string()))?
            {
                querymt_agent_kernel::agent::session_materializer::PreparedSessionResult::Prepared(prepared) => {
                    let actor_ref = prepared.actor_ref.clone();
                    (Some(prepared), actor_ref)
                }
                querymt_agent_kernel::agent::session_materializer::PreparedSessionResult::AlreadyRegistered(
                    session_ref,
                ) => (
                    None,
                    match session_ref.local() {
                        Some(local) => local.actor().clone(),
                        None => {
                            return Err(AgentError::Internal(format!(
                                "Session {} was registered without a local actor",
                                session_id
                            )));
                        }
                    },
                ),
            };

            let actor_id_raw = actor_ref.id().sequence_id();

            tracing::Span::current()
                .record("session_id", &session_id)
                .record("actor_id", actor_id_raw);

            if let Some(prepared) = prepared.as_ref() {
                // ── Phase 2: Register (lock held for microseconds) ──────────────
                querymt_agent_kernel::agent::session_registry::register_prepared_session(
                    &registry, prepared,
                )
                .await;

                // ── Phase 3: Finalize (NO lock held) ────────────────────────────
                materializer
                    .finalize_session_with_index(prepared, !restricted)
                    .await
                    .map_err(|e| AgentError::Internal(e.to_string()))?;
            }

            {
                let mut session_meta = self.session_meta.lock().await;
                session_meta.insert(session_id.clone(), (created_at, cwd.clone()));
            }

            let handoff = self
                .handoff_for_local_actor(&registry, &session_id, actor_ref.clone())
                .await;

            log::info!(
                "RemoteNodeManager: materialized session {} (actor_id={}, title={:?})",
                session_id,
                actor_id_raw,
                title
            );

            Ok(handoff)
        }
    }

    type MaterializationLocks = parking_lot::Mutex<HashMap<String, Weak<Mutex<()>>>>;

    struct MaterializationTicket<'a> {
        id: String,
        lock: Arc<Mutex<()>>,
        locks: &'a MaterializationLocks,
    }

    impl<'a> MaterializationTicket<'a> {
        fn new(locks: &'a MaterializationLocks, id: &str) -> Self {
            use std::collections::hash_map::Entry;
            let lock = match locks.lock().entry(id.to_owned()) {
                Entry::Occupied(entry) => {
                    entry.get().upgrade().expect("live materialization ticket")
                }
                Entry::Vacant(entry) => {
                    let lock = Arc::new(Mutex::new(()));
                    entry.insert(Arc::downgrade(&lock));
                    lock
                }
            };
            Self {
                id: id.to_owned(),
                lock,
                locks,
            }
        }
    }

    impl Drop for MaterializationTicket<'_> {
        fn drop(&mut self) {
            let mut locks = self.locks.lock();
            // Release the ticket's strong reference under the same lock used
            // to admit waiters, including when an awaiting caller is dropped.
            if Arc::strong_count(&self.lock) == 1 {
                locks.remove(&self.id);
            } else {
                // Drop before releasing the map lock so concurrent drops
                // cannot both count each other and leave an expired entry.
                drop(std::mem::take(&mut self.lock));
            }
        }
    }

    #[tokio::test]
    async fn cancelled_materialization_waiter_retires_its_ticket() {
        let locks = MaterializationLocks::default();
        let owner = MaterializationTicket::new(&locks, "session");
        let hold = owner.lock.lock().await;
        let waiter = MaterializationTicket::new(&locks, "session");
        assert!(Arc::ptr_eq(&owner.lock, &waiter.lock));
        let mut acquire = Box::pin(async move {
            let _guard = waiter.lock.lock().await;
        });
        assert!(futures_util::poll!(&mut acquire).is_pending());
        drop(acquire);
        assert!(locks.lock().contains_key("session"));
        drop(hold);
        drop(owner);
        assert!(locks.lock().is_empty());
    }

    // ── Helpers ───────────────────────────────────────────────────────────────

    /// Get the local hostname using `gethostname` syscall via std.
    fn get_hostname() -> String {
        // Try environment variable first (allows override)
        if let Ok(h) = std::env::var("HOSTNAME")
            && !h.is_empty()
        {
            return h;
        }
        // Fall back to running `hostname`
        std::process::Command::new("hostname")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string())
    }

    /// The members of `mesh_id` an admitted `requester` is told about: the
    /// peers this node knows through that mesh, never its LAN peers or the
    /// members of its other meshes (the joiner would save them as peers of
    /// this mesh, and learn about meshes it was not invited to).
    fn mesh_member_peers(mesh: &MeshHandle, mesh_id: &str, requester: &str) -> Vec<String> {
        let local = mesh.peer_id().to_string();
        mesh.mesh_state_store()
            .map(|store| store.read().mesh_peer_ids(mesh_id))
            .unwrap_or_default()
            .into_iter()
            .filter(|peer| peer != requester && *peer != local)
            .collect()
    }

    // ── Message handlers ──────────────────────────────────────────────────────

    #[expect(
        clippy::multiple_inherent_impl,
        reason = "baseline debt; split, do not copy"
    )]
    impl RemoteNodeManagerState {
        #[expect(clippy::large_futures, reason = "baseline debt; split, do not copy")]
        async fn create_session(
            &self,
            cwd: Option<String>,
            profile_id: Option<String>,
            fork_origin: Option<querymt_agent_kernel::session::domain::ForkOrigin>,
            peer: Option<&PeerTurn>,
        ) -> Result<CreateRemoteSessionResponse, AgentError> {
            let restricted = match peer {
                Some(peer) => peer.grant().await? != querymt_remote::peer_access::PeerGrant::Full,
                None => false,
            };
            if restricted && cwd.as_ref().is_some_and(|cwd| !cwd.is_empty()) {
                return Err(AgentError::MeshAccessDenied);
            }
            let cwd = if restricted { None } else { cwd };
            let cwd_path = cwd.as_ref().map(PathBuf::from);
            if let Some(ref path) = cwd_path
                && !path.is_absolute()
            {
                return Err(AgentError::Internal(format!(
                    "cwd must be an absolute path, got: {}",
                    path.display()
                )));
            }

            // Explicit profile IDs belong to this owner; never fall back on failure.
            let profiles = self.profile_host();
            let owner_runtime = match profiles.as_ref() {
                Some(profiles) => Some(match profile_id.as_deref() {
                    Some(id) if id.trim().is_empty() => {
                        return Err(AgentError::Internal("profile_id must be nonempty".into()));
                    }
                    Some(id) => profiles.runtime_for_profile(id).await?,
                    None => {
                        let active = profiles.active_profile_id().await;
                        profiles.runtime_for_profile(&active).await?
                    }
                }),
                None if profile_id.is_some() => {
                    return Err(AgentError::Internal(
                        "owner profiles are not configured".into(),
                    ));
                }
                None => None,
            };
            let config = owner_runtime
                .as_ref()
                .map(|runtime| runtime.handle().config.clone())
                .unwrap_or_else(|| self.config.clone());
            let materializer = owner_runtime.as_ref().map_or_else(
                || self.session_materializer.clone(),
                |runtime| runtime.handle().session_materializer.clone(),
            );
            if restricted && !materializer.supports_restricted_cold_resume() {
                return Err(AgentError::MeshAccessDenied);
            }
            if let Some(peer) = peer {
                peer.check_session_mutation().await?;
            }
            let execution = config.execution_config_snapshot();
            let session_context = match peer.filter(|_| restricted) {
                Some(peer) => {
                    config
                        .provider
                        .create_peer_session(peer.schedule_origin(), &execution)
                        .await
                }
                None => {
                    config
                        .provider
                        .create_session_with_isolation_intent(
                            cwd_path.clone(),
                            None,
                            fork_origin,
                            &execution,
                            None,
                        )
                        .await
                }
            }
            .map_err(|e| AgentError::Internal(e.to_string()))?;

            let session = session_context.session();
            let session_id = session.public_id.clone();
            if let (Some(profiles), Some(runtime)) = (profiles.as_ref(), &owner_runtime)
                && let Err(error) = profiles
                    .set_session_binding(&session_id, runtime.session_binding())
                    .await
            {
                config
                    .provider
                    .history_store()
                    .delete_session(&session_id)
                    .await
                    .map_err(|cleanup| {
                        AgentError::Internal(format!(
                            "{error:#}; failed to remove unbound session '{session_id}': {cleanup}"
                        ))
                    })?;
                return Err(AgentError::Internal(format!("{error:#}")));
            }
            let title = session.name.clone();
            let created_at = session
                .created_at
                .map(|ts| ts.unix_timestamp())
                .unwrap_or_else(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0)
                });

            tracing::Span::current().record("session_id", &session_id);

            let handoff = self
                .materialize_remote_session(
                    session_id.clone(),
                    cwd_path,
                    cwd.clone(),
                    title.clone(),
                    created_at,
                    peer,
                )
                .await?;

            Ok(CreateRemoteSessionResponse {
                session_id,
                handoff,
                cwd,
                title,
                created_at,
            })
        }
    }

    impl Message<CreateRemoteSession> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<CreateRemoteSessionResponse, AgentError>>;

        #[tracing::instrument(
            name = "remote.node_manager.create_session",
            skip(self, ctx),
            fields(
                cwd = msg.cwd.as_deref().unwrap_or("<none>"),
                session_id = tracing::field::Empty,
                actor_id = tracing::field::Empty,
            )
        )]
        #[expect(clippy::large_futures, reason = "baseline debt; split, do not copy")]
        async fn handle(
            &mut self,
            msg: CreateRemoteSession,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            // Capture shared state for the spawned task
            let shared_state = self.shared_state.clone();

            // Spawn the work as a background task
            ctx.spawn(async move { shared_state.create_session(msg.cwd, None, None, None).await })
        }
    }

    impl Message<CreateRemoteDelegationSession> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<CreateRemoteSessionResponse, AgentError>>;

        #[tracing::instrument(
            name = "remote.node_manager.create_delegation_session",
            skip(self, ctx),
            fields(session_id = tracing::field::Empty)
        )]
        #[expect(clippy::large_futures, reason = "baseline debt; split, do not copy")]
        async fn handle(
            &mut self,
            msg: CreateRemoteDelegationSession,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let state = self.shared_state.clone();
            ctx.spawn(async move {
                state
                    .create_session(
                        msg.cwd,
                        None,
                        Some(querymt_agent_kernel::session::domain::ForkOrigin::Delegation),
                        None,
                    )
                    .await
            })
        }
    }

    impl Message<ForkRemoteSession> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<ForkRemoteSessionResponse, AgentError>>;

        #[tracing::instrument(
            name = "remote.node_manager.fork_session",
            skip(self, ctx),
            fields(
                source_session_id = %msg.source_session_id,
                message_id = ?msg.message_id,
                cursor_id = ?msg.cursor_id,
                session_id = tracing::field::Empty,
                actor_id = tracing::field::Empty,
            )
        )]
        async fn handle(
            &mut self,
            msg: ForkRemoteSession,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            self.handle_fork(msg, None, ctx).await
        }
    }

    #[expect(
        clippy::multiple_inherent_impl,
        reason = "baseline debt; split, do not copy"
    )]
    impl RemoteNodeManager {
        #[expect(
            clippy::excessive_nesting,
            clippy::large_futures,
            reason = "baseline debt; split, do not copy"
        )]
        async fn handle_fork(
            &self,
            msg: ForkRemoteSession,
            peer: Option<Arc<PeerTurn>>,
            ctx: &mut Context<
                Self,
                kameo::reply::DelegatedReply<Result<ForkRemoteSessionResponse, AgentError>>,
            >,
        ) -> kameo::reply::DelegatedReply<Result<ForkRemoteSessionResponse, AgentError>> {
            let shared_state = self.shared_state.clone();
            ctx.spawn(async move {
                let restricted = match &peer {
                    Some(peer) => peer.grant().await? != querymt_remote::peer_access::PeerGrant::Full,
                    None => false,
                };
                let profiles = shared_state.profile_host();
                let source_binding = match profiles.as_ref() {
                    Some(_) => {
                        let mut found = None;
                        for host in shared_state.session_hosts.iter() {
                            found = host.session_binding(&msg.source_session_id).await;
                            if found.is_some() {
                                break;
                            }
                        }
                        found
                    }
                    None => None,
                };
                let owner_runtime = match profiles.as_ref() {
                    Some(profiles) => Some(match &source_binding {
                        Some(binding) => profiles.runtime_for_profile(&binding.profile_id).await?,
                        None => {
                            let active = profiles.active_profile_id().await;
                            profiles.runtime_for_profile(&active).await?
                        }
                    }),
                    None => None,
                };
                let (config, materializer) = match &owner_runtime {
                    Some(runtime) => {
                        let handle = runtime
                            .session_handle(
                                source_binding
                                    .as_ref()
                                    .and_then(|binding| binding.agent_id.as_deref()),
                            )
                            .ok_or_else(|| {
                                AgentError::Internal("Unknown source session runtime".into())
                            })?;
                        (handle.config.clone(), handle.session_materializer.clone())
                    }
                    None => (
                        shared_state.config.clone(),
                        shared_state.session_materializer.clone(),
                    ),
                };
                if restricted && !materializer.supports_restricted_cold_resume() {
                    return Err(AgentError::MeshAccessDenied);
                }
                let session = config
                    .provider
                    .history_store()
                    .get_session(&msg.source_session_id)
                    .await
                    .map_err(|e| AgentError::Internal(e.to_string()))?
                    .ok_or_else(|| AgentError::SessionNotFound {
                        session_id: msg.source_session_id.clone(),
                    })?;

                // The owner forks exactly as a local `session/fork` does, so
                // the target rules, isolation and read-only checks agree.
                // Client-facing refusals keep their ACP code and data, so the
                // viewer reports what a local fork would.
                let fork_error = crate::error_mapping::from_fork_error;
                materializer
                    .ensure_writable(&msg.source_session_id)
                    .await
                    .map_err(fork_error)?;
                // Older viewers send an empty ID for "the last message".
                let message_id = msg.message_id.filter(|id| !id.is_empty());
                let meta = message_id.as_ref().map(|message_id| {
                    let mut meta = serde_json::Map::new();
                    meta.insert(
                        "querymt".to_string(),
                        serde_json::json!({ "message_id": message_id }),
                    );
                    meta
                });
                let forked_session_id = match peer.as_ref().filter(|_| restricted) {
                    // A restricted peer's fork stays confined to its origin.
                    // `supports_restricted_cold_resume` (checked above) rules
                    // out workspace isolation, so a plain copy is equivalent.
                    Some(peer) => {
                        let store = config.provider.history_store();
                        let history = store
                            .get_history(&msg.source_session_id)
                            .await
                            .map_err(|e| AgentError::Internal(e.to_string()))?;
                        let target_message_id =
                            querymt_agent_kernel::agent::session_materializer::resolve_fork_target(
                                msg.cursor_id.as_deref(),
                                meta.as_ref(),
                                &history,
                            )
                            .map_err(fork_error)?;
                        peer.check_session_mutation().await?;
                        store
                            .fork_peer_session(
                                &msg.source_session_id,
                                &target_message_id,
                                peer.schedule_origin(),
                            )
                            .await
                            .map_err(|e| AgentError::Internal(e.to_string()))?
                    }
                    None => {
                        let mut fork_request = querymt_agent_core::protocol::ForkSessionRequest::new(
                            querymt_agent_core::protocol::SessionId::from(msg.source_session_id.clone()),
                            session.cwd.clone().unwrap_or_default(),
                        );
                        if let Some(cursor_id) = &msg.cursor_id {
                            fork_request.cursor_id = Some(cursor_id.clone().into());
                        }
                        if let Some(meta) = meta {
                            fork_request = fork_request.meta(meta);
                        }
                        if let Some(peer) = &peer {
                            peer.check_session_mutation().await?;
                        }
                        materializer
                            .prepare_fork_session(fork_request)
                            .await
                            .map_err(fork_error)?
                            .session_id
                            .to_string()
                    }
                };

                if let (Some(profiles), Some(runtime)) =
                    (profiles.as_ref(), &owner_runtime)
                {
                    let mut binding = runtime.session_binding();
                    binding.agent_id = source_binding
                        .as_ref()
                        .and_then(|binding| binding.agent_id.clone());
                    if let Err(error) = profiles.set_session_binding(&forked_session_id, binding).await {
                        config.provider.history_store().delete_session(&forked_session_id).await.map_err(|cleanup| {
                            AgentError::Internal(format!("{error:#}; failed to remove unbound fork '{forked_session_id}': {cleanup}"))
                        })?;
                        return Err(AgentError::Internal(format!("{error:#}")));
                    }
                }

                let forked_session = config
                    .provider
                    .history_store()
                    .get_session(&forked_session_id)
                    .await
                    .map_err(|e| AgentError::Internal(e.to_string()))?
                    .ok_or_else(|| AgentError::SessionNotFound {
                        session_id: forked_session_id.clone(),
                    })?;

                let cwd_path = forked_session.cwd.clone();
                let cwd = cwd_path.as_ref().map(|path| path.display().to_string());
                let title = forked_session.name.clone().or(session.name.clone());
                let created_at = forked_session
                    .created_at
                    .map(|ts| ts.unix_timestamp())
                    .unwrap_or_else(|| {
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0)
                    });

                tracing::Span::current().record("session_id", &forked_session_id);

                let handoff = match shared_state
                    .materialize_remote_session(
                        forked_session_id.clone(),
                        cwd_path,
                        cwd.clone(),
                        title.clone(),
                        created_at,
                        peer.as_deref(),
                    )
                    .await
                {
                    Ok(handoff) => handoff,
                    Err(error) => {
                        // The fork exists only to be handed to the viewer:
                        // remove it so a failed handoff leaves nothing behind.
                        // As with any session delete, an isolated fork's
                        // workspace record is retained.
                        if let Err(cleanup) = config
                            .provider
                            .history_store()
                            .delete_session(&forked_session_id)
                            .await
                        {
                            tracing::warn!(
                                session_id = %forked_session_id,
                                %cleanup,
                                "failed to remove fork after a failed handoff"
                            );
                        }
                        if profiles.is_some() {
                            for host in shared_state.session_hosts.iter() {
                                host.forget(&forked_session_id).await;
                            }
                        }
                        return Err(error);
                    }
                };

                Ok(ForkRemoteSessionResponse {
                    session_id: forked_session_id,
                    handoff,
                    cwd,
                    title,
                    created_at,
                })
            })
        }
    }

    impl Message<CreateRemoteSessionWithProfile> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<CreateRemoteSessionResponse, AgentError>>;
        #[expect(clippy::large_futures, reason = "baseline debt; split, do not copy")]
        async fn handle(
            &mut self,
            msg: CreateRemoteSessionWithProfile,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let state = self.shared_state.clone();
            ctx.spawn(async move {
                state
                    .create_session(msg.cwd, Some(msg.profile_id), None, None)
                    .await
            })
        }
    }

    impl Message<PeerNodeRequest<CreateRemoteSession>> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<CreateRemoteSessionResponse, AgentError>>;

        #[expect(clippy::large_futures, reason = "baseline debt; split, do not copy")]
        async fn handle(
            &mut self,
            msg: PeerNodeRequest<CreateRemoteSession>,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let state = self.shared_state.clone();
            ctx.spawn(async move {
                state
                    .create_session(msg.request.cwd, None, None, Some(&msg.authority))
                    .await
            })
        }
    }

    impl Message<PeerNodeRequest<CreateRemoteSessionWithProfile>> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<CreateRemoteSessionResponse, AgentError>>;

        #[expect(clippy::large_futures, reason = "baseline debt; split, do not copy")]
        async fn handle(
            &mut self,
            msg: PeerNodeRequest<CreateRemoteSessionWithProfile>,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let state = self.shared_state.clone();
            ctx.spawn(async move {
                state
                    .create_session(
                        msg.request.cwd,
                        Some(msg.request.profile_id),
                        None,
                        Some(&msg.authority),
                    )
                    .await
            })
        }
    }

    impl Message<PeerNodeRequest<ForkRemoteSession>> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<ForkRemoteSessionResponse, AgentError>>;

        async fn handle(
            &mut self,
            msg: PeerNodeRequest<ForkRemoteSession>,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            self.handle_fork(msg.request, Some(msg.authority), ctx)
                .await
        }
    }

    impl Message<ListRemoteProfiles> for RemoteNodeManager {
        type Reply =
            kameo::reply::DelegatedReply<Result<serde_json::Value, agent_client_protocol::Error>>;
        async fn handle(
            &mut self,
            _: ListRemoteProfiles,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let profiles = self.shared_state.profile_host();
            ctx.spawn(async move {
                match profiles {
                    Some(host) => host.owner_profiles().await,
                    None => Ok(serde_json::json!({
                        "profiles": [],
                        "active_profile_id": serde_json::Value::Null,
                    })),
                }
            })
        }
    }

    #[expect(
        clippy::multiple_inherent_impl,
        reason = "baseline debt; split, do not copy"
    )]
    impl RemoteNodeManagerState {
        async fn ensure_delegate_session_owned(
            &self,
            session_id: &str,
        ) -> Result<(), agent_client_protocol::Error> {
            let session_id = session_id.trim();
            // Let the delegate request handler report malformed params.
            if session_id.is_empty() {
                return Ok(());
            }
            let store = self.config.provider.history_store();
            if store
                .get_session(session_id)
                .await
                .map_err(agent_client_protocol::Error::into_internal_error)?
                .is_some()
            {
                return Ok(());
            }
            for host in self.session_hosts.iter() {
                if host.session_binding(session_id).await.is_some() {
                    return Ok(());
                }
            }
            Err(agent_client_protocol::Error::new(
                agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND,
                "Session not found on its mesh owner",
            )
            .data(serde_json::json!({"sessionId": session_id})))
        }
    }

    impl Message<GetRemoteDelegateModels> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<
            Result<
                querymt_agent_kernel::control::delegate_models::DelegateAssignmentsInfo,
                agent_client_protocol::Error,
            >,
        >;
        async fn handle(
            &mut self,
            msg: GetRemoteDelegateModels,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            // Answered by the owner runtime's method table, from its own
            // binding and store; nothing is passed on to another node.
            let state = self.shared_state.clone();
            let runtime = state.runtime.clone();
            let configured = state.profile_host().is_some();
            ctx.spawn(async move {
                state
                    .ensure_delegate_session_owned(&msg.0.session_id)
                    .await?;
                runtime
                    .ask(
                        configured,
                        "querymt/session/delegateModels",
                        &msg.0,
                        agent_client_protocol::Error::invalid_params(),
                    )
                    .await
            })
        }
    }

    impl Message<SetRemoteDelegateModel> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<
            Result<
                querymt_agent_kernel::control::delegate_models::SetDelegateModelResponse,
                agent_client_protocol::Error,
            >,
        >;
        async fn handle(
            &mut self,
            msg: SetRemoteDelegateModel,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let state = self.shared_state.clone();
            let runtime = state.runtime.clone();
            let configured = state.profile_host().is_some();
            ctx.spawn(async move {
                state
                    .ensure_delegate_session_owned(&msg.0.session_id)
                    .await?;
                runtime
                    .ask(
                        configured,
                        "querymt/session/setDelegateModel",
                        &msg.0,
                        agent_client_protocol::Error::invalid_params()
                            .data(serde_json::json!({ "message": "profiles are not configured" })),
                    )
                    .await
            })
        }
    }

    impl Message<GetRemoteSessionProfile> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Option<RemoteSessionProfile>>;

        async fn handle(
            &mut self,
            msg: GetRemoteSessionProfile,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let shared_state = self.shared_state.clone();
            ctx.spawn(async move {
                let exists = shared_state
                    .config
                    .provider
                    .history_store()
                    .get_session(&msg.session_id)
                    .await
                    .ok()
                    .flatten()
                    .is_some();
                if !exists {
                    return None;
                }
                shared_state.session_profile(&msg.session_id).await
            })
        }
    }

    async fn owned_session_title(
        store: &dyn querymt_agent_core::session::store::SessionStore,
        session: &querymt_agent_core::session::store::Session,
    ) -> Option<String> {
        if let Some(name) = &session.name {
            return Some(name.clone());
        }
        if store.supports_session_naming() {
            return store
                .get_session_title(&session.public_id)
                .await
                .ok()
                .flatten()
                .and_then(|state| state.title);
        }
        store
            .get_initial_intent_snapshot(&session.public_id)
            .await
            .ok()
            .flatten()
            .map(|snapshot| {
                querymt_agent_core::session::projection::truncate_with_ellipsis(
                    &snapshot.summary,
                    80,
                )
            })
    }

    impl Message<ListRemoteSessions> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<ListRemoteSessionsResponse, AgentError>>;

        #[tracing::instrument(
            name = "remote.node_manager.list_sessions",
            skip(self, ctx),
            fields(count = tracing::field::Empty, total = tracing::field::Empty)
        )]
        async fn handle(
            &mut self,
            msg: ListRemoteSessions,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let shared_state = self.shared_state.clone();
            let hostname = self.node_name.clone().unwrap_or_else(get_hostname);

            ctx.spawn(async move {
                let offset = msg.offset.unwrap_or(0) as usize;
                let limit = msg.limit.unwrap_or(20).clamp(1, 100) as usize;

                let store = shared_state.config.provider.history_store();
                let all_sessions = store.list_sessions().await.map_err(|e| {
                    AgentError::Internal(format!("Failed to list persisted sessions: {}", e))
                })?;

                let ids_by_row: std::collections::HashMap<i64, String> = all_sessions
                    .iter()
                    .map(|session| (session.id, session.public_id.clone()))
                    .collect();
                let mut sorted = all_sessions;
                sorted.sort_by(|a, b| {
                    b.updated_at
                        .cmp(&a.updated_at)
                        .then_with(|| b.public_id.cmp(&a.public_id))
                });

                let total_count = sorted.len() as u32;
                let page: Vec<_> = sorted.into_iter().skip(offset).take(limit).collect();
                let page_len = page.len();

                let mut registry_live = std::collections::HashMap::new();
                for session in &page {
                    if let Some(session_ref) = shared_state.live_session(&session.public_id).await {
                        registry_live.insert(session.public_id.clone(), session_ref);
                    }
                }

                let mut infos = Vec::with_capacity(page_len);
                let loaded_profiles = shared_state.profile_host();
                let profiles = loaded_profiles.as_ref();
                let profile_names: std::collections::HashMap<_, _> = if let Some(profiles) = profiles {
                    profiles.list_profiles().await.unwrap_or_default().into_iter()
                        .map(|profile| (profile.id, profile.name)).collect()
                } else {
                    std::collections::HashMap::new()
                };
                for session in &page {
                    let profile = if profiles.is_some() {
                        store.get_session_runtime_binding(&session.public_id).await.ok().flatten().and_then(|binding| {
                            profile_names.get(&binding.profile_id).map(|label| (binding.profile_id, label.clone()))
                        })
                    } else { None };
                    let title = owned_session_title(store.as_ref(), session).await;

                    let created_at = session.created_at.map(|t| t.unix_timestamp()).unwrap_or(0);

                    let (actor_id, runtime_state) = match registry_live.get(&session.public_id) {
                        Some(session_ref) => {
                            let aid = session_ref
                                .local()
                                .map_or(0, |local| local.actor().id().sequence_id());
                            let state = match session_ref
                                .get_runtime_status_with_timeout(
                                    std::time::Duration::from_millis(200),
                                    std::time::Duration::from_millis(200),
                                )
                                .await
                            {
                                Ok(status) => match status.phase {
                                    querymt_agent_kernel::agent::messages::SessionRuntimePhase::Idle => {
                                        "idle".to_string()
                                    }
                                    querymt_agent_kernel::agent::messages::SessionRuntimePhase::Waiting => {
                                        "waiting".to_string()
                                    }
                                    querymt_agent_kernel::agent::messages::SessionRuntimePhase::CancelRequested => {
                                        "cancel_requested".to_string()
                                    }
                                    _ => "running".to_string(),
                                },
                                Err(_) => "active".to_string(),
                            };
                            (aid, Some(state))
                        }
                        None => (0, Some("persisted".to_string())),
                    };

                    infos.push(RemoteSessionSnapshot {
                        session_id: session.public_id.clone(),
                        actor_id,
                        cwd: session.cwd.as_ref().map(|p| p.display().to_string()),
                        created_at,
                        updated_at: session.updated_at.map(|t| t.unix_timestamp()),
                        title,
                        profile_id: profile.as_ref().map(|(id, _)| id.clone()),
                        profile_label: profile.map(|(_, label)| label),
                        peer_label: hostname.clone(),
                        runtime_state,
                        parent_session_id: session.parent_session_id.and_then(|id| ids_by_row.get(&id).cloned()),
                        fork_origin: session.fork_origin.as_ref().map(|origin| origin.to_string()),
                    });
                }

                let next_offset = if ((offset + page_len) as u32) < total_count {
                    Some((offset + page_len) as u32)
                } else {
                    None
                };

                tracing::Span::current()
                    .record("count", infos.len())
                    .record("total", total_count);

                Ok(ListRemoteSessionsResponse {
                    sessions: infos,
                    next_offset,
                    total_count,
                })
            })
        }
    }

    impl Message<GetSessionGlance> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<
            Result<
                Option<querymt_agent_protocol_types::session::reference::SessionGlance>,
                AgentError,
            >,
        >;

        async fn handle(
            &mut self,
            msg: GetSessionGlance,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let config = self.shared_state.config.clone();
            ctx.spawn(async move {
                use querymt_agent_core::session::location::SessionReference;
                let mut references = config
                    .provider
                    .history_store()
                    .lookup_session_references(std::slice::from_ref(&msg.session_id))
                    .await
                    .map_err(|error| AgentError::Internal(error.to_string()))?;
                if !matches!(
                    references.remove(&msg.session_id),
                    Some(SessionReference::Local { .. })
                ) {
                    return Ok(None);
                }
                Ok(Some(
                    querymt_agent_services::session::turns::session_glance(
                        config.provider.history_store().as_ref(),
                        config.storage.view_store().as_deref(),
                        &**config.event_sink.journal(),
                        &msg.session_id,
                    )
                    .await,
                ))
            })
        }
    }

    impl Message<GetRemoteSessionLifecycle> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<
            Result<querymt_agent_kernel::session::lifecycle::SessionLifecycle, AgentError>,
        >;

        async fn handle(
            &mut self,
            msg: GetRemoteSessionLifecycle,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let store = self.shared_state.config.provider.history_store();
            ctx.spawn(async move {
                querymt_agent_kernel::agent::handle::session_lifecycle::read_stored_session_lifecycle(
                    store.as_ref(),
                    &msg.session_id,
                )
                .await
                .map_err(|error| AgentError::Internal(error.to_string()))
            })
        }
    }

    impl Message<SetRemoteSessionLifecycle> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<
            Result<querymt_agent_kernel::session::lifecycle::SessionLifecycle, AgentError>,
        >;

        async fn handle(
            &mut self,
            msg: SetRemoteSessionLifecycle,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let state = self.shared_state.clone();
            ctx.spawn(async move { state.patch_session_lifecycle(msg, None).await })
        }
    }

    impl Message<PeerNodeRequest<SetRemoteSessionLifecycle>> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<
            Result<querymt_agent_kernel::session::lifecycle::SessionLifecycle, AgentError>,
        >;

        async fn handle(
            &mut self,
            msg: PeerNodeRequest<SetRemoteSessionLifecycle>,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let state = self.shared_state.clone();
            ctx.spawn(async move {
                state
                    .patch_session_lifecycle(msg.request, Some(&msg.authority))
                    .await
            })
        }
    }

    #[expect(
        clippy::multiple_inherent_impl,
        reason = "baseline debt; split, do not copy"
    )]
    impl RemoteNodeManagerState {
        async fn patch_session_lifecycle(
            &self,
            msg: SetRemoteSessionLifecycle,
            peer: Option<&PeerTurn>,
        ) -> Result<querymt_agent_kernel::session::lifecycle::SessionLifecycle, AgentError>
        {
            if let Some(peer) = peer {
                peer.check_session_mutation().await?;
            }
            querymt_agent_kernel::agent::handle::session_lifecycle::patch_stored_session_lifecycle(
                self.config.provider.history_store().as_ref(),
                &msg.session_id,
                &msg.patch,
            )
            .await
            .map_err(|error| AgentError::Internal(error.to_string()))
        }
    }

    impl Message<ListRemoteSessionsWithLifecycle> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<
            Result<ListRemoteSessionsWithLifecycleResponse, AgentError>,
        >;

        #[expect(
            clippy::excessive_nesting,
            reason = "baseline debt; split, do not copy"
        )]
        async fn handle(
            &mut self,
            msg: ListRemoteSessionsWithLifecycle,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let shared_state = self.shared_state.clone();
            let hostname = self.node_name.clone().unwrap_or_else(get_hostname);
            ctx.spawn(async move {
                use querymt_agent_kernel::session::lifecycle::{ArchiveFilter, ResolutionFilter};
                use querymt_agent_kernel::session::projection::SessionScope;

                let store = shared_state.config.provider.history_store();
                if !store.supports_session_lifecycle() {
                    return Err(AgentError::Internal(
                        "Session lifecycle is unsupported by the owner store".into(),
                    ));
                }
                let all_sessions = store.list_sessions().await.map_err(|error| {
                    AgentError::Internal(format!("Failed to list persisted sessions: {error}"))
                })?;
                let ids: Vec<_> = all_sessions
                    .iter()
                    .map(|session| session.public_id.clone())
                    .collect();
                let lifecycles = store.get_session_lifecycles(&ids).await.map_err(|error| {
                    AgentError::Internal(format!("Failed to load session lifecycles: {error}"))
                })?;
                let ids_by_row: HashMap<_, _> = all_sessions
                    .iter()
                    .map(|session| (session.id, session.public_id.clone()))
                    .collect();
                let requested_cwd = msg.cwd.as_deref().map(normalize_remote_cwd);
                let mut matching = Vec::new();
                for session in all_sessions {
                    let lifecycle = lifecycles.get(&session.public_id).cloned().ok_or_else(|| {
                        AgentError::Internal(format!(
                            "Owner store omitted lifecycle metadata for session {}",
                            session.public_id
                        ))
                    })?;
                    let resolution_matches = match msg.lifecycle.resolution {
                        ResolutionFilter::Any => true,
                        ResolutionFilter::Open => !lifecycle.resolved,
                        ResolutionFilter::Resolved => lifecycle.resolved,
                    };
                    let archive_matches = match msg.lifecycle.archive {
                        ArchiveFilter::Any => true,
                        ArchiveFilter::Excluded => !lifecycle.archived,
                        ArchiveFilter::Only => lifecycle.archived,
                    };
                    let cwd_matches = requested_cwd.as_ref().is_none_or(|requested| {
                        session
                            .cwd
                            .as_deref()
                            .is_some_and(|cwd| normalize_remote_cwd(&cwd.display().to_string()) == *requested)
                    });
                    let has_parent = session.parent_session_id.is_some();
                    let scope_matches = match msg.scope {
                        SessionScope::All => true,
                        SessionScope::Root => {
                            !has_parent
                                && session.fork_origin != Some(querymt_agent_kernel::session::domain::ForkOrigin::Delegation)
                        }
                        SessionScope::Forks => session.fork_origin == Some(querymt_agent_kernel::session::domain::ForkOrigin::User),
                        SessionScope::Delegates => session.fork_origin == Some(querymt_agent_kernel::session::domain::ForkOrigin::Delegation),
                        SessionScope::Children => has_parent,
                    };
                    if resolution_matches && archive_matches && cwd_matches && scope_matches {
                        matching.push((session, lifecycle));
                    }
                }
                matching.sort_by(|(a, _), (b, _)| {
                    b.updated_at
                        .cmp(&a.updated_at)
                        .then_with(|| b.public_id.cmp(&a.public_id))
                });

                let total_count = u32::try_from(matching.len()).map_err(|_| {
                    AgentError::Internal("Remote session count exceeds protocol limits".into())
                })?;
                let offset = msg.offset.unwrap_or(0) as usize;
                let limit = msg.limit.unwrap_or(20).clamp(1, 100) as usize;
                let page: Vec<_> = matching.into_iter().skip(offset).take(limit).collect();
                let page_len = page.len();
                let mut registry_live = HashMap::new();
                for (session, _) in &page {
                    if let Some(session_ref) = shared_state.live_session(&session.public_id).await {
                        registry_live.insert(session.public_id.clone(), session_ref);
                    }
                }
                let mut sessions = Vec::with_capacity(page_len);
                for (session, lifecycle) in page {
                    let session_id = session.public_id.clone();
                    let parent_session_id = session
                        .parent_session_id
                        .and_then(|id| ids_by_row.get(&id).cloned());
                    let profile = shared_state.session_profile(&session_id).await;
                    let title = owned_session_title(store.as_ref(), &session).await;
                    let (actor_id, runtime_state) = match registry_live.get(&session_id) {
                        Some(session_ref) => {
                            let actor_id = session_ref
                                .local()
                                .map_or(0, |local| local.actor().id().sequence_id());
                            let runtime_state = match session_ref
                                .get_runtime_status_with_timeout(
                                    std::time::Duration::from_millis(200),
                                    std::time::Duration::from_millis(200),
                                )
                                .await
                            {
                                Ok(status) => match status.phase {
                                    querymt_agent_kernel::agent::messages::SessionRuntimePhase::Idle => "idle",
                                    querymt_agent_kernel::agent::messages::SessionRuntimePhase::Waiting => "waiting",
                                    querymt_agent_kernel::agent::messages::SessionRuntimePhase::CancelRequested => {
                                        "cancel_requested"
                                    }
                                    _ => "running",
                                }
                                .to_string(),
                                Err(_) => "active".to_string(),
                            };
                            (actor_id, Some(runtime_state))
                        }
                        None => (0, Some("persisted".to_string())),
                    };
                    let snapshot = RemoteSessionSnapshot {
                        session_id,
                        actor_id,
                        cwd: session.cwd.map(|cwd| cwd.display().to_string()),
                        created_at: session
                            .created_at
                            .map(|value| value.unix_timestamp())
                            .unwrap_or(0),
                        updated_at: session.updated_at.map(|value| value.unix_timestamp()),
                        title,
                        profile_id: profile.as_ref().map(|profile| profile.profile_id.clone()),
                        profile_label: profile.map(|profile| profile.profile_label),
                        peer_label: hostname.clone(),
                        runtime_state,
                        parent_session_id,
                        fork_origin: session.fork_origin.map(|origin| origin.to_string()),
                    };
                    sessions.push(RemoteSessionLifecycleSnapshot { session: snapshot, lifecycle });
                }
                let next_offset = (offset + page_len < total_count as usize)
                    .then(|| u32::try_from(offset + page_len).ok())
                    .flatten();
                Ok(ListRemoteSessionsWithLifecycleResponse {
                    sessions,
                    next_offset,
                    total_count,
                })
            })
        }
    }

    fn normalize_remote_cwd(cwd: &str) -> String {
        let path = std::path::Path::new(cwd);
        if path.is_absolute() {
            path.components()
                .collect::<std::path::PathBuf>()
                .display()
                .to_string()
        } else {
            cwd.to_string()
        }
    }

    impl Message<CreateRemoteSchedule> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<CreateRemoteScheduleResponse, AgentError>>;

        async fn handle(
            &mut self,
            _: CreateRemoteSchedule,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            ctx.spawn(async {
                Err(AgentError::AdmissionRejected {
                    reason: "remote schedule creation requires an authenticated peer origin".into(),
                })
            })
        }
    }

    impl Message<PeerNodeRequest<CreateRemoteSchedule>> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<CreateRemoteScheduleResponse, AgentError>>;

        async fn handle(
            &mut self,
            msg: PeerNodeRequest<CreateRemoteSchedule>,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let state = self.shared_state.clone();
            ctx.spawn(async move { state.create_schedule(msg.request, msg.authority).await })
        }
    }

    impl Message<PeerNodeRequest<ListRemoteSchedules>> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<ListRemoteSchedulesResponse, AgentError>>;

        async fn handle(
            &mut self,
            msg: PeerNodeRequest<ListRemoteSchedules>,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let state = self.shared_state.clone();
            ctx.spawn(async move {
                let authority = TurnAuthority::External(msg.authority);
                authority.check().await?;
                let mut schedules = state
                    .list_schedules(msg.request.session_id.as_deref())
                    .await?;
                schedules.retain(|schedule| authority.owns_schedule(&schedule.config.origin));
                Ok(ListRemoteSchedulesResponse { schedules })
            })
        }
    }

    impl<M: RemoteScheduleAction> Message<PeerNodeRequest<M>> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<(), AgentError>>;

        async fn handle(
            &mut self,
            msg: PeerNodeRequest<M>,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let state = self.shared_state.clone();
            let id = msg.request.schedule_id().to_owned();
            ctx.spawn(async move {
                state
                    .schedule_control()?
                    .apply(Some(msg.authority), M::ACTION, &id)
                    .await
            })
        }
    }

    /// A sessions-only peer cannot stop a runtime whose turn it could not
    /// cancel; the session stays loaded. The owner's stop removes it only once
    /// the actor has stopped.
    #[cfg(test)]
    #[tokio::test]
    async fn peer_stop_keeps_a_session_running_an_owner_turn() {
        use kameo::actor::Spawn;
        use querymt_agent_kernel::agent::session_actor::RunSlot;
        use querymt_agent_kernel::agent::turn_control::ActiveRun;
        use querymt_remote::{
            MeshAccessStore, MeshStateStore,
            peer_access::{GrantStore, PeerGrant, PeerGrantKey},
        };

        let (config, _plugins) = crate::test_helpers::fixtures::test_agent_config().await;
        let session_id = config
            .provider
            .history_store()
            .create_session(None, None, None, None)
            .await
            .unwrap()
            .public_id;
        let registry = Arc::new(Mutex::new(SessionRegistry::new(config.clone())));
        let manager = RemoteNodeManager::spawn(RemoteNodeManager::new(
            config.clone(),
            registry.clone(),
            std::sync::Arc::new(querymt_agent_kernel::agent::SessionMaterializer::new(
                config.clone(),
            )),
            None,
            None,
        ));
        let mut session = SessionActor::new(
            config.clone(),
            session_id.clone(),
            querymt_agent_kernel::agent::core::SessionRuntime::new(
                None,
                HashMap::new(),
                querymt_agent_kernel::agent::core::McpToolState::empty(),
            ),
        );
        session.run = RunSlot::Running(
            ActiveRun::new(
                querymt_agent_core::model::TurnId::new(),
                1,
                tokio_util::sync::CancellationToken::new(),
            ),
            TurnAuthority::Local,
        );
        let session = SessionActor::spawn(session);
        registry.lock().await.insert(
            session_id.clone(),
            std::sync::Arc::new(
                querymt_agent_kernel::agent::local_session::LocalSession::new(
                    session_id.clone(),
                    session.clone(),
                    config.clone(),
                ),
            ),
        );

        let dir = tempfile::tempdir().unwrap();
        let grants = Arc::new(MeshAccessStore::new(
            MeshStateStore::shared(&dir.path().join("mesh_state.json")).unwrap(),
        ));
        let key = PeerGrantKey {
            host: NodeId::from_peer_id(libp2p::PeerId::random()),
            peer: NodeId::from_peer_id(libp2p::PeerId::random()),
        };
        let grant = PeerGrant::Custom {
            sessions: true,
            filesystem: false,
            shell: false,
            providers: vec![],
        };
        grants
            .replace_grant(&key, uuid::Uuid::nil(), grant.clone())
            .await
            .unwrap();
        let peer = PeerTurn::test_peer(key, grant, grants);

        let denied = manager
            .ask(PeerNodeRequest {
                authority: peer,
                request: StopRemoteSessionRuntime {
                    session_id: session_id.clone(),
                },
            })
            .await;
        assert!(matches!(
            denied,
            Err(kameo::error::SendError::HandlerError(
                AgentError::MeshAccessDenied
            ))
        ));
        assert!(session.is_alive());
        assert!(registry.lock().await.get(&session_id).is_some());

        manager
            .ask(StopRemoteSessionRuntime {
                session_id: session_id.clone(),
            })
            .await
            .expect("owner stop");
        assert!(!session.is_alive());
        assert!(registry.lock().await.get(&session_id).is_none());
    }

    impl Message<ListRemoteSchedules> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<ListRemoteSchedulesResponse, AgentError>>;

        async fn handle(
            &mut self,
            msg: ListRemoteSchedules,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let shared_state = self.shared_state.clone();
            ctx.spawn(async move {
                let schedules = shared_state
                    .list_schedules(msg.session_id.as_deref())
                    .await?;
                Ok(ListRemoteSchedulesResponse { schedules })
            })
        }
    }

    impl<M: RemoteScheduleAction> Message<M> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<(), AgentError>>;

        async fn handle(&mut self, msg: M, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
            let shared_state = self.shared_state.clone();
            let id = msg.schedule_id().to_owned();
            ctx.spawn(async move {
                shared_state
                    .schedule_control()?
                    .apply(None, M::ACTION, &id)
                    .await
            })
        }
    }

    impl Message<StopRemoteSessionRuntime> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<(), AgentError>>;

        async fn handle(
            &mut self,
            msg: StopRemoteSessionRuntime,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let state = self.shared_state.clone();
            ctx.spawn(async move { state.stop_session_runtime(msg, None).await })
        }
    }

    impl Message<PeerNodeRequest<StopRemoteSessionRuntime>> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<(), AgentError>>;

        async fn handle(
            &mut self,
            msg: PeerNodeRequest<StopRemoteSessionRuntime>,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let state = self.shared_state.clone();
            ctx.spawn(async move {
                state
                    .stop_session_runtime(msg.request, Some(&msg.authority))
                    .await
            })
        }
    }

    #[expect(
        clippy::multiple_inherent_impl,
        reason = "baseline debt; split, do not copy"
    )]
    impl RemoteNodeManagerState {
        /// Stop a session's runtime and unload it.
        ///
        /// The registry entry is removed only once the actor has stopped, so a
        /// stop that could not be confirmed returns an error and can be
        /// retried against the same actor. The per-session materialization
        /// lock keeps a concurrent resume from spawning a second actor while
        /// the first one stops.
        #[tracing::instrument(
            name = "remote.node_manager.stop_session_runtime",
            skip(self, peer),
            fields(session_id = %msg.session_id, found = tracing::field::Empty)
        )]
        async fn stop_session_runtime(
            &self,
            msg: StopRemoteSessionRuntime,
            peer: Option<&Arc<PeerTurn>>,
        ) -> Result<(), AgentError> {
            // Bound shutdown latency so stop requests cannot hang forever
            // if an actor is unresponsive.
            const SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

            tracing::debug!(
                session_id = %msg.session_id,
                "StopRemoteSessionRuntime started"
            );
            let ticket = MaterializationTicket::new(&self.materialization_locks, &msg.session_id);
            let _materializing = ticket.lock.lock().await;
            let registry = self.session_registry(&msg.session_id).await?;
            let session_ref = registry.lock().await.get(&msg.session_id).cloned();
            let Some(session_ref) = session_ref else {
                tracing::Span::current().record("found", false);
                return Err(AgentError::SessionNotFound {
                    session_id: msg.session_id.clone(),
                });
            };
            tracing::Span::current().record("found", true);

            let session = match session_ref.local() {
                Some(local) => local.clone(),
                // An owner registry holds local actors; drop anything else.
                None => {
                    registry.lock().await.remove(&msg.session_id);
                    return Ok(());
                }
            };
            let actor = session.actor().clone();
            tracing::debug!(
                session_id = %msg.session_id,
                timeout_ms = SHUTDOWN_TIMEOUT.as_millis(),
                "StopRemoteSessionRuntime beginning session shutdown"
            );
            let not_stopped = |error: &dyn std::fmt::Display| AgentError::SessionTimeout {
                details: format!("session {} did not stop: {error}", msg.session_id),
            };
            let requested = match peer {
                // The session checks the peer's grant and turn ownership in
                // the handler that stops it.
                Some(peer) => session
                    .shutdown(
                        querymt_agent_kernel::agent::session_actor::TurnAuthority::External(
                            peer.clone(),
                        ),
                        querymt_agent_kernel::agent::local_session::CallTimeouts::uniform(
                            SHUTDOWN_TIMEOUT,
                        ),
                    )
                    .await
                    .map_err(|error| match error {
                        querymt_agent_kernel::agent::local_session::LocalCallError::Handler(
                            error,
                        ) => Err(error),
                        other => Ok(other.to_string()),
                    }),
                None => actor
                    .tell(querymt_agent_kernel::agent::messages::Shutdown)
                    .mailbox_timeout(SHUTDOWN_TIMEOUT)
                    .send()
                    .await
                    .map_err(|error| Ok(error.to_string())),
            };
            let requested = match requested {
                Ok(()) => Ok(()),
                Err(Err(error)) => return Err(error),
                Err(Ok(error)) => Err(error),
            };
            // An actor that is no longer running has stopped already.
            if let Err(error) = requested
                && actor.is_alive()
            {
                return Err(not_stopped(&error));
            }
            tokio::time::timeout(SHUTDOWN_TIMEOUT, actor.wait_for_shutdown())
                .await
                .map_err(|_| not_stopped(&"shutdown timed out"))?;
            registry
                .lock()
                .await
                .remove_local_if_same_actor(&msg.session_id, actor.id());

            // Ensure this session's re-registration closure is removed from the
            // mesh handle so repeated create/stop cycles don't leak entries.
            if let Some(ref mesh) = self.mesh {
                let runtime = crate::MeshRuntimeHandle::from(mesh.clone());
                for scope in runtime.active_scopes() {
                    let dht_name = crate::scope::scoped_session(&scope, &msg.session_id);
                    runtime.deregister_actor(&dht_name);
                }
            }

            log::info!(
                "RemoteNodeManager: stopped runtime for session {}",
                msg.session_id
            );
            tracing::debug!(
                session_id = %msg.session_id,
                "StopRemoteSessionRuntime completed successfully"
            );
            Ok(())
        }
    }

    impl Message<ResumeRemoteSession> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<CreateRemoteSessionResponse, AgentError>>;

        #[tracing::instrument(
            name = "remote.node_manager.resume_session",
            skip(self, ctx),
            fields(session_id = %msg.session_id)
        )]
        #[expect(clippy::large_futures, reason = "baseline debt; split, do not copy")]
        async fn handle(
            &mut self,
            msg: ResumeRemoteSession,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let state = self.shared_state.clone();
            ctx.spawn(async move { state.resume_session(msg.session_id, None).await })
        }
    }

    impl Message<PeerNodeRequest<ResumeRemoteSession>> for RemoteNodeManager {
        type Reply = kameo::reply::DelegatedReply<Result<CreateRemoteSessionResponse, AgentError>>;

        #[expect(clippy::large_futures, reason = "baseline debt; split, do not copy")]
        async fn handle(
            &mut self,
            msg: PeerNodeRequest<ResumeRemoteSession>,
            ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let state = self.shared_state.clone();
            ctx.spawn(async move {
                state
                    .resume_session(msg.request.session_id, Some(msg.authority.as_ref()))
                    .await
            })
        }
    }

    #[expect(
        clippy::multiple_inherent_impl,
        reason = "baseline debt; split, do not copy"
    )]
    impl RemoteNodeManagerState {
        #[expect(clippy::large_futures, reason = "baseline debt; split, do not copy")]
        async fn resume_session(
            &self,
            session_id: String,
            peer: Option<&PeerTurn>,
        ) -> Result<CreateRemoteSessionResponse, AgentError> {
            if let Some(peer) = peer {
                peer.grant().await?;
            }
            let session = self
                .config
                .provider
                .history_store()
                .get_session(&session_id)
                .await
                .map_err(|e| AgentError::Internal(e.to_string()))?
                .ok_or_else(|| AgentError::SessionNotFound {
                    session_id: session_id.clone(),
                })?;
            let store = self.config.provider.history_store();
            let title = owned_session_title(store.as_ref(), &session).await;
            let cwd_path = session.cwd;
            let cwd = cwd_path.as_ref().map(|p| p.display().to_string());
            let created_at = session
                .created_at
                .unwrap_or_else(time::OffsetDateTime::now_utc)
                .unix_timestamp();
            let handoff = self
                .materialize_remote_session(
                    session_id.clone(),
                    cwd_path,
                    cwd.clone(),
                    title.clone(),
                    created_at,
                    peer,
                )
                .await?;
            Ok(CreateRemoteSessionResponse {
                session_id,
                handoff,
                cwd,
                title,
                created_at,
            })
        }
    }

    impl Message<GetNodeInfo> for RemoteNodeManager {
        type Reply = Result<NodeInfo, AgentError>;

        #[tracing::instrument(
            name = "remote.node_manager.get_node_info",
            skip(self, _ctx),
            fields(hostname = tracing::field::Empty, active_sessions = tracing::field::Empty)
        )]
        async fn handle(
            &mut self,
            _msg: GetNodeInfo,
            _ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let hostname = self.node_name.clone().unwrap_or_else(get_hostname);

            let active_sessions = {
                let registry = self.shared_state.registry.lock().await;
                registry.len()
            };

            tracing::Span::current()
                .record("hostname", &hostname)
                .record("active_sessions", active_sessions);

            let node_id = self
                .shared_state
                .mesh
                .as_ref()
                .map(|m| NodeId::from_peer_id(*m.peer_id()))
                .ok_or(AgentError::MeshNotBootstrapped)?;

            let config = &self.shared_state.config;
            let mut capabilities = vec!["filesystem".to_owned()];
            if config.tool_config.policy
                != querymt_agent_kernel::agent::core::ToolPolicy::ProviderOnly
                && config.is_tool_allowed(querymt_agent_config::config::ToolRef::builtin("shell"))
            {
                capabilities.insert(0, "shell".to_owned());
            }
            Ok(NodeInfo {
                node_id,
                hostname,
                capabilities,
                active_sessions: Some(active_sessions),
            })
        }
    }

    impl Message<AdmissionRequest> for RemoteNodeManager {
        type Reply = Result<AdmissionResponse, AdmissionRejection>;

        #[tracing::instrument(
            name = "remote.node_manager.admission",
            // `msg` is skipped: it holds the invite id or the whole membership
            // token, which must not be recorded through `Debug`.
            skip_all,
            fields(variant = tracing::field::Empty, peer_id = tracing::field::Empty)
        )]
        async fn handle(
            &mut self,
            msg: AdmissionRequest,
            _ctx: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            use crate::invite::InviteStore;

            match msg {
                // ── First join: consume the invite, issue a membership token ──
                AdmissionRequest::Invite {
                    invite_id,
                    mesh_name,
                    peer_id,
                } => {
                    tracing::Span::current()
                        .record("variant", "Invite")
                        .record("peer_id", &peer_id);

                    let Some(ref mesh) = self.shared_state.mesh else {
                        return Err(AdmissionRejection::NoMeshHandle);
                    };

                    let Some(store_arc) = mesh.invite_store() else {
                        return Err(AdmissionRejection::NoInviteStore);
                    };

                    let parsed_peer = match peer_id.parse::<libp2p::PeerId>() {
                        Ok(peer) => peer,
                        Err(_) => {
                            return Err(AdmissionRejection::InvalidPeerId);
                        }
                    };
                    let keypair = mesh.keypair().clone();

                    let result = store_arc.write().admit_peer(
                        &invite_id,
                        &peer_id,
                        &keypair,
                        mesh_name.as_deref(),
                    );

                    match result {
                        Ok(token) => {
                            log::info!(
                                "AdmissionRequest::Invite: admitted peer {} via invite {}",
                                peer_id,
                                invite_id
                            );

                            // Persist admitted peer to mesh_state.json for reconnection support
                            if let Some(mesh_state_store) = mesh.mesh_state_store()
                                && let Err(e) = mesh_state_store
                                    .write()
                                    .add_admitted_peer(&token.mesh_id, token.clone())
                            {
                                log::warn!(
                                    "Failed to persist admitted peer {} to mesh state: {}",
                                    peer_id,
                                    e
                                );
                            }

                            // Transport acceptance alone is not scope authorization.
                            // Associate only after the invite has been validated.
                            mesh.join_iroh_scope(&token.mesh_id, vec![parsed_peer]);
                            let existing_peers = mesh_member_peers(mesh, &token.mesh_id, &peer_id);
                            Ok(AdmissionResponse::Admitted {
                                membership_token: token,
                                existing_peers,
                            })
                        }
                        Err(e) => {
                            log::warn!(
                                "AdmissionRequest::Invite: rejected peer {} ({})",
                                peer_id,
                                e
                            );
                            Err(AdmissionRejection::Denied(e.to_string()))
                        }
                    }
                }

                // ── Reconnect: verify the self-contained membership token ──────
                AdmissionRequest::Token {
                    membership_token,
                    peer_id,
                } => {
                    tracing::Span::current()
                        .record("variant", "Token")
                        .record("peer_id", &peer_id);

                    if membership_token.peer_id != peer_id {
                        log::warn!(
                            "AdmissionRequest::Token: peer_id mismatch: token={} request={}",
                            membership_token.peer_id,
                            peer_id
                        );
                        return Err(AdmissionRejection::PeerIdMismatch);
                    }

                    let Some(mesh) = self.shared_state.mesh.as_ref() else {
                        return Err(AdmissionRejection::NoMeshHandle);
                    };
                    let parsed_peer = match peer_id.parse::<libp2p::PeerId>() {
                        Ok(peer) => peer,
                        Err(_) => {
                            return Err(AdmissionRejection::InvalidPeerId);
                        }
                    };
                    let scope = crate::MeshScopeId::Iroh {
                        mesh_id: membership_token.mesh_id.clone(),
                    };
                    if !mesh.active_scopes().contains(&scope) {
                        return Err(AdmissionRejection::NotAMember);
                    }
                    // Membership tokens are issued by the host whose identity namespaces the
                    // scope. A valid signature from any other key is not admission authority.
                    if membership_token
                        .mesh_id
                        .split_once(':')
                        .map(|(host, _)| host)
                        != Some(membership_token.admitted_by.as_str())
                    {
                        return Err(AdmissionRejection::Denied(
                            "membership issuer is not the scope host".into(),
                        ));
                    }
                    match InviteStore::verify_membership_token(&membership_token) {
                        Ok(()) => {
                            log::info!(
                                "AdmissionRequest::Token: readmitted peer {} (admitted_by={})",
                                peer_id,
                                membership_token.admitted_by
                            );
                            mesh.join_iroh_scope(&membership_token.mesh_id, vec![parsed_peer]);
                            let existing_peers =
                                mesh_member_peers(mesh, &membership_token.mesh_id, &peer_id);
                            Ok(AdmissionResponse::Readmitted { existing_peers })
                        }
                        Err(e) => {
                            log::warn!(
                                "AdmissionRequest::Token: rejected peer {} ({})",
                                peer_id,
                                e
                            );
                            Err(AdmissionRejection::Denied(e.to_string()))
                        }
                    }
                }
            }
        }
    }

    // ── RemoteActor + RemoteMessage registrations ─────────────────────────────

    impl kameo::remote::RemoteActor for RemoteNodeManager {
        const REMOTE_ID: &'static str = "querymt::RemoteNodeManager";
    }

    macro_rules! remote_node_msg_impl {
        ($msg_ty:ty, $remote_id:expr) => {
            impl kameo::remote::RemoteMessage<$msg_ty> for RemoteNodeManager {
                const REMOTE_ID: &'static str = $remote_id;
            }
        };
    }

    remote_node_msg_impl!(CreateRemoteSession, "querymt::CreateRemoteSession");
    remote_node_msg_impl!(
        CreateRemoteDelegationSession,
        "querymt::CreateRemoteDelegationSession"
    );
    remote_node_msg_impl!(ForkRemoteSession, "querymt::ForkRemoteSession");
    remote_node_msg_impl!(ListRemoteSessions, "querymt::ListRemoteSessions");
    remote_node_msg_impl!(GetSessionGlance, "querymt::GetSessionGlance");
    remote_node_msg_impl!(
        GetRemoteSessionLifecycle,
        "querymt::GetRemoteSessionLifecycle"
    );
    remote_node_msg_impl!(
        SetRemoteSessionLifecycle,
        "querymt::SetRemoteSessionLifecycle"
    );
    remote_node_msg_impl!(
        ListRemoteSessionsWithLifecycle,
        "querymt::ListRemoteSessionsWithLifecycle"
    );
    remote_node_msg_impl!(GetRemoteSessionProfile, "querymt::GetRemoteSessionProfile");
    remote_node_msg_impl!(
        StopRemoteSessionRuntime,
        "querymt::StopRemoteSessionRuntime"
    );
    remote_node_msg_impl!(ResumeRemoteSession, "querymt::ResumeRemoteSession");
    remote_node_msg_impl!(
        CreateRemoteSessionWithProfile,
        "querymt::CreateRemoteSessionWithProfile"
    );
    remote_node_msg_impl!(ListRemoteProfiles, "querymt::ListRemoteProfiles");
    remote_node_msg_impl!(GetRemoteDelegateModels, "querymt::GetRemoteDelegateModels");
    remote_node_msg_impl!(SetRemoteDelegateModel, "querymt::SetRemoteDelegateModel");
    remote_node_msg_impl!(GetNodeInfo, "querymt::GetNodeInfo");
    remote_node_msg_impl!(CreateRemoteSchedule, "querymt::CreateRemoteSchedule");
    remote_node_msg_impl!(ListRemoteSchedules, "querymt::ListRemoteSchedules");
    remote_node_msg_impl!(PauseRemoteSchedule, "querymt::PauseRemoteSchedule");
    remote_node_msg_impl!(ResumeRemoteSchedule, "querymt::ResumeRemoteSchedule");
    remote_node_msg_impl!(TriggerRemoteSchedule, "querymt::TriggerRemoteSchedule");
    remote_node_msg_impl!(DeleteRemoteSchedule, "querymt::DeleteRemoteSchedule");
    remote_node_msg_impl!(AdmissionRequest, "querymt::AdmissionRequest");
}
