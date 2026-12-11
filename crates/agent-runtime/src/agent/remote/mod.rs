//! The mesh: remote sessions (`RemoteSession`, a `SessionEndpoint` over the
//! wire messages), the session gateway that serves local sessions to peers,
//! and the mesh's other services. All of it is gated behind the `remote`
//! cargo feature.

#[cfg(feature = "remote")]
pub mod actor_ref;
#[cfg(feature = "remote")]
pub(crate) mod admission;
#[cfg(feature = "remote")]
pub(crate) mod attachments;
pub mod dht_name;
#[cfg(feature = "remote")]
pub(crate) mod endpoints;
#[cfg(feature = "remote")]
pub mod event_backfill;
pub mod event_forwarder;
#[cfg(feature = "remote")]
pub mod event_relay;
#[cfg(feature = "remote")]
pub mod identity;
#[cfg(feature = "remote")]
pub mod invite;
#[cfg(feature = "remote")]
pub(crate) mod model_enumerator;
pub mod node_id;
pub mod node_manager;
#[cfg(feature = "remote")]
pub mod peer_routing;
#[cfg(feature = "remote")]
pub mod qr;
pub mod routing;
pub mod scope;

#[cfg(feature = "remote")]
pub mod mesh;

#[cfg(feature = "remote")]
pub mod mesh_state;

#[cfg(feature = "remote")]
pub mod transport;

#[cfg(feature = "remote")]
pub mod cached_transport;

#[cfg(feature = "remote")]
pub(crate) mod mesh_provider;
#[cfg(feature = "remote")]
pub(crate) mod provider_catalog_backend;

#[cfg(feature = "remote")]
pub(crate) mod peer_turn;
#[cfg(feature = "remote")]
pub(crate) mod provider_host_backend;

#[cfg(feature = "remote")]
pub mod remote_setup;

#[cfg(feature = "remote")]
pub(crate) mod remote_actor_impl;

#[cfg(feature = "remote")]
pub(crate) mod remote_call;

#[cfg(feature = "remote")]
pub(crate) mod error_mapping;
#[cfg(feature = "remote")]
pub(crate) mod model_source;
#[cfg(feature = "remote")]
pub(crate) mod session_exports;
#[cfg(feature = "remote")]
pub(crate) mod session_listing;

#[cfg(feature = "remote")]
pub mod session_gateway;

#[cfg(feature = "remote")]
pub mod wire;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod tests;

#[cfg(test)]
mod actor_ref_tests;

#[cfg(all(test, feature = "remote"))]
mod session_operation;

// ── Test modules (remote feature) ────────────────────────────────────────────

#[cfg(all(any(test, feature = "test-support"), feature = "remote"))]
#[doc(hidden)]
pub mod test_helpers;

#[cfg(all(test, feature = "remote"))]
mod provider_host_tests;

#[cfg(all(test, feature = "remote"))]
mod mesh_provider_tests;

#[cfg(all(test, feature = "remote"))]
mod remote_setup_tests;

#[cfg(all(test, feature = "remote"))]
mod event_relay_mesh_tests;

#[cfg(all(test, feature = "remote"))]
mod integration_tests;

#[cfg(all(test, feature = "remote"))]
mod provider_routing_tests;

#[cfg(all(test, feature = "remote"))]
mod concurrent_materialization_tests;

#[cfg(all(test, feature = "remote"))]
mod provider_host_responsiveness_tests;

#[cfg(feature = "remote")]
pub use actor_ref::RemoteSession;
#[cfg(feature = "remote")]
pub use attachments::{CachedNodeEntry, RemoteNodeMetadataCache};
#[cfg(feature = "remote")]
pub use cached_transport::{CachedDynMeshTransport, CachedMeshTransport};
pub use event_forwarder::EventForwarder;
#[cfg(feature = "remote")]
pub use event_relay::{EventRelayActor, RelayLagged, RelayedEvent};
#[cfg(feature = "remote")]
pub use mesh::join_mesh_via_invite;
#[cfg(feature = "remote")]
pub use mesh::{MeshError, MeshHandle, PeerEvent, bootstrap_mesh_runtime};
#[cfg(feature = "remote")]
pub use mesh_state::{MeshLocalRole, MeshStateEntry, MeshStateStore, MeshStatus};
pub use node_id::NodeId;
#[cfg(feature = "remote")]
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
#[cfg(feature = "remote")]
pub use querymt_remote::MeshChatProvider;
#[cfg(feature = "remote")]
pub use querymt_remote::{
    DirectoryMode, IrohMeshConfig, LanDiscovery, LanMeshConfig, MeshRuntimeConfig,
    MeshTransportMode,
};
pub use querymt_remote::{ProviderHostActor, StreamReceiverActor};

#[cfg(feature = "remote")]
pub use querymt_remote::{
    CancelProviderStreamRequest, GetProviderStreamStatus, ProviderChatRequest,
    ProviderChatResponse, ProviderStreamPhase, ProviderStreamRequest, ProviderStreamStatus,
    RenewProviderStreamLease, StreamChunkRelay, StreamRelayMessage,
};
#[cfg(feature = "remote")]
pub use querymt_remote::{
    GetRouterStatus, ProviderStreamRouterActor as SessionStreamRouterActor, RequestPhase,
    RoutedRequestStatus, RoutedStreamRelayMessage,
};
#[cfg(feature = "remote")]
pub use querymt_remote::{MeshRuntimeHandle, MeshScopeHandle};
#[cfg(feature = "remote")]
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
#[cfg(feature = "remote")]
pub use transport::{DynMeshTransport, MeshTransport};

/// Log and tracing targets come from module paths. After the crate split the
/// runtime's paths start with `querymt_agent_runtime`, so a bare
/// `querymt_agent=debug` filter keeps matching every agent crate (both
/// `env_logger` and `tracing_subscriber::EnvFilter` match targets by string
/// prefix), while a deeper filter written against the old facade path does not.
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
            "runtime log targets must keep the `querymt_agent` prefix, got {REMOTE_PATH}"
        );
        assert_eq!(
            REMOTE_PATH,
            "querymt_agent_runtime::agent::remote::log_target_tests"
        );
        assert_eq!(
            node_manager_target(),
            "querymt_agent_runtime::agent::remote::node_manager"
        );
    }

    #[test]
    fn env_logger_filters_match_runtime_targets() {
        let target = node_manager_target();
        // The documented bare filter covers the runtime crate.
        assert!(env_logger_enables("querymt_agent=debug", &target));
        // The documented deep filter (docs/docs/agent/mesh.md) uses the new path.
        assert!(env_logger_enables(
            "querymt_agent_runtime::agent::remote=debug",
            &target
        ));
        // A deep filter written against the old facade path no longer matches.
        assert!(!env_logger_enables(
            "querymt_agent::agent::remote=debug",
            &target
        ));
        // Unrelated filters stay off.
        assert!(!env_logger_enables("libp2p=debug", &target));
    }

    #[test]
    fn tracing_env_filters_match_runtime_targets() {
        assert!(tracing_enables!("querymt_agent=debug"));
        assert!(tracing_enables!(
            "querymt_agent_runtime::agent::remote=debug"
        ));
        assert!(!tracing_enables!("querymt_agent::agent::remote=debug"));
        assert!(!tracing_enables!("libp2p=debug"));
    }
}
