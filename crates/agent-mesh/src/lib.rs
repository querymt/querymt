// Lint guardrails (see "Lint guardrails" in AGENTS.md; thresholds in clippy.toml).
// Suppress with `#[expect(.., reason = "..")]`, never `#[allow]`: an `expect` fails
// the build once the code no longer needs it, so the suppressions only shrink.
#![warn(
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::dbg_macro,
    clippy::multiple_inherent_impl,
    clippy::todo
)]
#![cfg_attr(
    not(test),
    warn(
        clippy::excessive_nesting,
        clippy::fn_params_excessive_bools,
        clippy::large_futures,
        clippy::struct_excessive_bools,
        clippy::too_many_lines
    )
)]
#![warn(unreachable_pub)]
#![recursion_limit = "256"]
//! `querymt-agent-mesh`: the mesh as an extension of the runtime. Remote
//! sessions (`RemoteSession`, a `SessionEndpoint` over the wire messages), the
//! session gateway that serves local sessions to peers, the node manager, the
//! mesh control methods and the mesh's other services. The composition root
//! lists [`extension::factories`] (design D2).

pub mod actor_ref;
pub(crate) mod admission;
pub mod api;
pub(crate) mod attachments;
pub mod builtin_tools;
pub mod control;
pub mod dht_name;
pub(crate) mod endpoints;
pub mod event_backfill;
pub mod event_forwarder;
pub mod event_relay;
pub mod extension;
pub mod handle;
pub mod identity;
pub mod invite;
pub(crate) mod model_enumerator;
pub mod node_id;
pub mod node_manager;
pub mod peer_routing;
pub mod qr;
pub mod routing;
pub mod scope;

pub mod mesh;

pub mod mesh_state;

pub mod transport;

pub mod cached_transport;

pub(crate) mod mesh_provider;
pub(crate) mod provider_catalog_backend;

pub(crate) mod peer_turn;
pub(crate) mod provider_host_backend;

pub mod remote_setup;

pub(crate) mod remote_actor_impl;

pub(crate) mod remote_call;

pub(crate) mod error_mapping;
pub(crate) mod model_source;
pub(crate) mod session_exports;
pub(crate) mod session_listing;

pub mod session_gateway;

pub mod wire;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod actor_ref_tests;

#[cfg(test)]
mod session_operation;

// ── Test modules (remote feature) ────────────────────────────────────────────

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_helpers;

#[cfg(test)]
mod provider_host_tests;

#[cfg(test)]
mod mesh_provider_tests;

#[cfg(test)]
mod event_relay_mesh_tests;

#[cfg(test)]
mod integration_tests;

#[cfg(test)]
mod provider_routing_tests;

#[cfg(test)]
mod concurrent_materialization_tests;

#[cfg(test)]
mod provider_host_responsiveness_tests;

#[cfg(test)]
mod session_actor_mesh_tests;

#[cfg(test)]
mod tool_calls_mesh_tests;

#[cfg(test)]
mod error_mesh_tests;

#[cfg(test)]
mod handle_mesh_tests;

#[cfg(test)]
mod capabilities_mesh_tests;

#[cfg(test)]
mod mcp_resume_mesh_tests;

pub use actor_ref::RemoteSession;
pub use attachments::{CachedNodeEntry, RemoteNodeMetadataCache};
pub use cached_transport::{CachedDynMeshTransport, CachedMeshTransport};
pub use event_forwarder::EventForwarder;
pub use event_relay::{EventRelayActor, RelayLagged, RelayedEvent};
pub use mesh::join_mesh_via_invite;
pub use mesh::{MeshError, MeshHandle, PeerEvent, bootstrap_mesh_runtime};
pub use mesh_state::{MeshLocalRole, MeshStateEntry, MeshStateStore, MeshStatus};
pub use node_id::NodeId;
pub use node_manager::{
    CreateRemoteDelegationSession, CreateRemoteSchedule, CreateRemoteScheduleResponse,
    CreateRemoteSession, CreateRemoteSessionResponse, DeleteRemoteSchedule, ForkRemoteSession,
    ForkRemoteSessionResponse, GetNodeInfo, GetRemoteSessionLifecycle, GetRemoteSessionProfile,
    ListRemoteSchedules, ListRemoteSchedulesResponse, ListRemoteSessions,
    ListRemoteSessionsWithLifecycle, PauseRemoteSchedule, RemoteNodeManager, RemoteSessionProfile,
    ResumeRemoteSchedule, ResumeRemoteSession, SetRemoteSessionLifecycle, StopRemoteSessionRuntime,
    TriggerRemoteSchedule,
};
pub use node_manager::{
    ListRemoteSessionsResponse, ListRemoteSessionsWithLifecycleResponse, NodeInfo,
    RemoteSessionLifecycleSnapshot, RemoteSessionSnapshot,
};
pub use querymt_remote::MeshChatProvider;
pub use querymt_remote::{
    DirectoryMode, IrohMeshConfig, LanDiscovery, LanMeshConfig, MeshRuntimeConfig,
    MeshTransportMode,
};
pub use querymt_remote::{ProviderHostActor, StreamReceiverActor};

pub use querymt_remote::{
    CancelProviderStreamRequest, GetProviderStreamStatus, ProviderChatRequest,
    ProviderChatResponse, ProviderStreamPhase, ProviderStreamRequest, ProviderStreamStatus,
    RenewProviderStreamLease, StreamChunkRelay, StreamRelayMessage,
};
pub use querymt_remote::{
    GetRouterStatus, ProviderStreamRouterActor as SessionStreamRouterActor, RequestPhase,
    RoutedRequestStatus, RoutedStreamRelayMessage,
};
pub use querymt_remote::{MeshRuntimeHandle, MeshScopeHandle};
pub use remote_setup::{
    LocalMeshActorRefs, register_local_mesh_actor_scope, remote_members_from_config,
    spawn_and_register_local_mesh_actors, spawn_and_register_local_mesh_actors_with_name,
};
pub use routing::{
    ClearRoute, ListRoutes, ResolvePeer, RouteConfirmation, RouteTarget, RoutingActor,
    RoutingPolicy, RoutingSnapshot, RoutingSnapshotHandle, SetProviderTarget, SetSessionTarget,
    UnresolvePeer, new_routing_snapshot_handle,
};
pub use scope::{MeshScopeId, MeshTransportKind};
pub use transport::{DynMeshTransport, MeshTransport};

/// The mesh's methods on the runtime handle and on the provider, as traits
/// (extension traits of kernel types; `use ... as _` brings them in scope).
pub use handle::{
    remote_mesh::RemoteMeshExt, remote_nodes::RemoteNodesExt,
    remote_session_load::RemoteSessionLoadExt, remote_sessions::RemoteSessionsExt,
};
pub use mesh_provider::SessionProviderMeshExt;

/// Log and tracing targets come from module paths. The mesh's paths start
/// with `querymt_agent_mesh` (they were `querymt_agent_kernel::agent::remote`
/// before the mesh package existed), so a bare `querymt_agent=debug` filter
/// keeps matching every agent crate (both `env_logger` and
/// `tracing_subscriber::EnvFilter` match targets by string prefix), while a
/// filter written against the old paths does not.
#[cfg(test)]
mod log_target_tests {
    use tracing_subscriber::EnvFilter;
    use tracing_subscriber::layer::SubscriberExt;

    const REMOTE_PATH: &str = module_path!();

    fn node_manager_target() -> String {
        // The module path of `remote::node_manager`, a real log site.
        let parent = REMOTE_PATH
            .strip_suffix("::log_target_tests")
            .expect("test module path ends with ::log_target_tests");
        format!("{parent}::node_manager")
    }

    fn env_logger_enables(filter: &str, target: &str) -> bool {
        use log::Log;
        let logger = env_logger::Builder::new().parse_filters(filter).build();
        let metadata = log::Metadata::builder()
            .level(log::Level::Debug)
            .target(target)
            .build();
        logger.enabled(&metadata)
    }

    /// Evaluates `tracing::enabled!` at a fresh call site (tracing caches
    /// interest per call site) under an `EnvFilter` built from `$filter`.
    macro_rules! tracing_enables {
        ($filter:expr) => {{
            let subscriber = tracing_subscriber::registry().with(EnvFilter::new($filter));
            tracing::subscriber::with_default(subscriber, || {
                tracing::enabled!(target: REMOTE_PATH, tracing::Level::DEBUG)
            })
        }};
    }

    #[test]
    fn agent_log_targets_keep_querymt_agent_prefix() {
        assert!(
            REMOTE_PATH.starts_with("querymt_agent"),
            "mesh log targets must keep the `querymt_agent` prefix, got {REMOTE_PATH}"
        );
        assert_eq!(REMOTE_PATH, "querymt_agent_mesh::log_target_tests");
        assert_eq!(node_manager_target(), "querymt_agent_mesh::node_manager");
    }

    #[test]
    fn env_logger_filters_match_runtime_targets() {
        let target = node_manager_target();
        // The documented bare filter covers the mesh crate.
        assert!(env_logger_enables("querymt_agent=debug", &target));
        // The documented deep filter (docs/docs/agent/mesh.md) uses the package path.
        assert!(env_logger_enables("querymt_agent_mesh=debug", &target));
        // A deep filter written against the old runtime path no longer matches.
        assert!(!env_logger_enables(
            "querymt_agent_kernel::agent::remote=debug",
            &target
        ));
        // Unrelated filters stay off.
        assert!(!env_logger_enables("libp2p=debug", &target));
    }

    #[test]
    fn tracing_env_filters_match_runtime_targets() {
        assert!(tracing_enables!("querymt_agent=debug"));
        assert!(tracing_enables!("querymt_agent_mesh=debug"));
        assert!(!tracing_enables!(
            "querymt_agent_kernel::agent::remote=debug"
        ));
        assert!(!tracing_enables!("libp2p=debug"));
    }
}
