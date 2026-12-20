#![doc = "Reusable mesh and remote provider primitives for QueryMT."]

pub mod identity;
pub mod invite;
pub mod iroh_config;
pub mod iroh_diagnostics;
#[cfg(feature = "kameo-mesh")]
pub mod mesh_bootstrap;
#[cfg(feature = "kameo-mesh")]
pub mod mesh_client;
pub mod mesh_config;
#[cfg(feature = "kameo-mesh")]
pub mod mesh_events;
#[cfg(feature = "kameo-mesh")]
pub mod mesh_handle;
#[cfg(feature = "kameo-mesh")]
pub mod mesh_ingress;
#[cfg(feature = "kameo-mesh")]
pub mod mesh_routes;
#[cfg(feature = "kameo-mesh")]
pub mod mesh_runtime;
pub mod mesh_runtime_config;
#[cfg(feature = "kameo-mesh")]
pub mod mesh_runtime_support;
pub mod mesh_state;
mod metered_provider;
pub use metered_provider::MeteredProvider;
pub mod model_pass;
pub use model_pass::{ModelPass, ModelPassClaim, ModelPassError, ModelPassExpectation};
pub mod names;
pub mod node_id;
pub mod peer_access;
pub mod provider_backend;
pub mod provider_backend_helpers;
pub mod provider_catalog;
pub mod provider_client;
pub mod provider_client_runtime;
#[cfg(feature = "kameo-mesh")]
pub mod provider_host_actor;
pub mod provider_host_error;
#[cfg(feature = "kameo-mesh")]
pub mod provider_host_support;
pub mod provider_protocol;
#[cfg(feature = "kameo-mesh")]
pub mod provider_share;
#[cfg(feature = "kameo-mesh")]
pub mod provider_stream_router;
pub mod provider_stream_state;
#[cfg(feature = "kameo-mesh")]
pub mod provider_transport;
#[cfg(feature = "qr")]
pub mod qr;
pub mod remote_chat_provider;
#[cfg(feature = "kameo-mesh")]
pub mod request_timeout;
#[cfg(feature = "kameo-mesh")]
pub mod runtime_handle;
pub mod runtime_helpers;
pub mod scope;
pub mod stream_router_protocol;
mod transport_failure;

pub use identity::*;
pub use invite::*;
pub use iroh_config::{IrohDnsConfig, IrohDnsFallback, IrohDnsNameserver, IrohDnsProtocol};
pub use iroh_diagnostics::{
    IrohLookupServiceDiagnostics, IrohMetricsDiagnostics, IrohRelayDiagnostics,
    IrohTransportDiagnostics,
};
#[cfg(feature = "kameo-mesh")]
pub use mesh_bootstrap::mesh_state_path;
#[cfg(feature = "kameo-mesh")]
pub use mesh_client::{
    KameoMeshClientTransport, MeshChatProvider, find_provider_on_mesh,
    release_session_stream_receivers, session_stream_receiver_count,
};
pub use mesh_config::{MeshError, MeshTransportMode};
#[cfg(feature = "kameo-mesh")]
pub use mesh_events::{MeshEvent, PeerEvent};
#[cfg(feature = "kameo-mesh")]
pub use mesh_handle::{
    MeshEgress, MeshHandle, PendingTeardown, ReRegisterFn, RemoteLookupError, ScopeTeardown,
};
#[cfg(feature = "kameo-mesh")]
pub use mesh_routes::{MeshRoute, RouteTable};
#[cfg(feature = "kameo-mesh")]
pub use mesh_runtime::{bootstrap_mesh_runtime, bootstrap_mesh_runtime_with_policy};
pub use mesh_runtime_config::{
    DirectoryMode, IrohMeshConfig, LanDiscovery, LanMeshConfig, MeshRuntimeConfig,
};
pub use mesh_state::{
    MeshAccessStore, MeshLocalRole, MeshState, MeshStateEntry, MeshStateStore, MeshStatus,
    PendingAdmission, default_mesh_state_path,
};
pub use names::{NODE_MANAGER, event_relay, node_manager_for_peer, provider_host, session};
pub use node_id::NodeId;
pub use provider_backend::{ProviderBuildRequest, RemoteProviderBackend};
pub use provider_backend_helpers::{
    ClosureProviderBackend, ModelAllowlistBackend, RegistryProviderBackend, StaticCatalogBackend,
    StaticProviderBackend,
};
#[cfg(feature = "kameo-mesh")]
pub use provider_catalog::{
    GetProviderCatalog, ProviderCatalogActor, fallback_provider_host_catalog,
};
pub use provider_catalog::{
    ProviderCatalogBackend, ProviderCatalogEntry, ProviderCatalogNodeInfo, ProviderCatalogSnapshot,
};
pub use provider_client::RemoteProviderClientConfig;
pub use provider_client_runtime::{
    CancelStreamFuture, PeerAliveFuture, PollStreamContext, RemoteProviderClientCore,
    RemoteProviderClientTransport, RenewLeaseFuture, StreamPeerAliveFn, StreamRenewFn,
};
#[cfg(feature = "kameo-mesh")]
pub use provider_host_actor::ProviderHostActor;
pub use provider_host_error::RemoteProviderHostError;
#[cfg(feature = "kameo-mesh")]
pub use provider_host_support::{
    StreamReceiverActor, build_provider_for_request, merge_remote_provider_params,
    params_for_remote_provider,
};
pub use provider_protocol::{
    CancelProviderStreamRequest, GenericProviderStreamRequest, GetProviderContractInfo,
    GetProviderStreamStatus, ITEM_AWARE_CHAT_CONTRACT_VERSION, ProviderChatRequest,
    ProviderChatResponse, ProviderContractInfo, ProviderStreamPhase, ProviderStreamRequest,
    ProviderStreamStatus, RenewProviderStreamLease, StreamChunkRelay, StreamRelayMessage,
    default_stream_heartbeat_secs, default_stream_lease_ttl_secs, keep_stream_message_buffered,
    messages_require_item_aware_contract, relay_message_is_terminal, should_ack_relay_message,
};
#[cfg(feature = "kameo-mesh")]
pub use provider_share::ProviderShare;
#[cfg(feature = "kameo-mesh")]
pub use provider_stream_router::{
    AttachStreamConsumer, DetachStreamConsumer, ProviderStreamRouterActor, RegisterRequest,
    RouterError,
};
pub use provider_stream_state::RemoteProviderStreamState;
#[cfg(feature = "kameo-mesh")]
pub use provider_transport::{
    remote_send_error_base, remote_send_error_to_llm_error_no_handler, should_retry_remote_send,
};
pub use remote_chat_provider::RemoteChatProvider;
#[cfg(feature = "kameo-mesh")]
pub use runtime_handle::{MeshRuntimeHandle, MeshScopeHandle};
pub use runtime_helpers::{enabled_transports_from_mode, mode_has_transport, scoped_actor_name};
pub use scope::scoped_provider_catalog;
pub use scope::{
    MeshScopeId, MeshTransportKind, scoped_event_relay, scoped_node_manager,
    scoped_node_manager_for_peer, scoped_provider_host, scoped_session,
};
pub use stream_router_protocol::{
    GetRouterStatus, RequestPhase, RoutedRequestStatus, RoutedStreamRelayMessage,
    terminal_request_phase,
};
pub use transport_failure::{
    DeliveryCertainty, RemoteTransportFailure, RemoteTransportFailureKind,
};
#[cfg(feature = "kameo-mesh")]
pub use transport_failure::{
    classify_infallible_remote_send_error, classify_remote_send_error,
    classify_remote_send_error_with_timeout_message, destination_is_gone,
};

// Tests never touch the user's home: the test binary gets a scratch home and an
// in-memory credential store before `main` (`querymt_utils::test_home`).
#[cfg(test)]
#[ctor::ctor(unsafe)]
fn isolate_test_home() {
    querymt_utils::test_home::isolate();
}
