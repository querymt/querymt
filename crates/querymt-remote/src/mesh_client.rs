use crate::mesh_ingress::{SharingCallError, SharingRejection};
use crate::provider_share::guarded::MeteredChat;
use crate::request_timeout::{SharingAskError, ask};
use crate::{
    AttachStreamConsumer, CancelProviderStreamRequest, GenericProviderStreamRequest,
    GetProviderCatalog, GetProviderContractInfo, GetProviderStreamStatus, MeshHandle, MeshScopeId,
    NodeId, ProviderCatalogActor, ProviderCatalogSnapshot, ProviderContractInfo, ProviderHostActor,
    ProviderStreamRouterActor, ProviderStreamStatus, RegisterRequest, RemoteChatProvider,
    RemoteProviderClientConfig, RemoteProviderClientCore, RemoteProviderClientTransport,
    StreamRelayMessage, scoped_provider_catalog, scoped_provider_host,
};
use async_trait::async_trait;
use kameo::actor::Spawn;
use libp2p::PeerId;
use querymt::LLMProvider;
use querymt::chat::{ChatCall, ChatCapabilities, ChatOutput, ChatProvider, ChatStream};
use querymt::completion::{CompletionProvider, CompletionRequest, CompletionResponse};
use querymt::embedding::EmbeddingProvider;
use querymt::error::LLMError;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{RwLock, mpsc};

static PROVIDER_HOST_CACHE: OnceLock<
    RwLock<HashMap<String, kameo::actor::RemoteActorRef<ProviderHostActor>>>,
> = OnceLock::new();
type StreamRouterKey = (PeerId, PeerId, String);
/// A stream router and the inbound router its relay route is registered on.
type StreamRouterEntry = (
    kameo::actor::ActorRef<ProviderStreamRouterActor>,
    std::sync::Weak<crate::mesh_ingress::InboundRouter>,
);
type StreamRouters = RwLock<HashMap<StreamRouterKey, StreamRouterEntry>>;
static STREAM_ROUTER_CACHE: OnceLock<StreamRouters> = OnceLock::new();

fn provider_host_peer(target_locator: &str) -> Result<PeerId, LLMError> {
    target_locator
        .rsplit_once("::provider_host::peer::")
        .and_then(|(_, peer)| peer.parse().ok())
        .ok_or_else(|| {
            LLMError::ProviderError(format!("Invalid provider host locator '{target_locator}'"))
        })
}

fn require_provider_host_peer(expected: PeerId, resolved: Option<&PeerId>) -> Result<(), LLMError> {
    if resolved == Some(&expected) {
        Ok(())
    } else {
        Err(LLMError::ProviderError(format!(
            "Provider host lookup did not resolve to expected peer '{expected}'"
        )))
    }
}

const STALE_PROVIDER_HOST: &str = "mesh_provider_host_unavailable";

fn provider_dispatch_error<E: std::fmt::Display>(
    error: kameo::error::RemoteSendError<E>,
) -> Result<LLMError, E> {
    use kameo::error::RemoteSendError;
    use querymt::error::{ProviderErrorKind, ProviderFailure};
    if matches!(
        error,
        RemoteSendError::ActorNotRunning | RemoteSendError::UnknownActor { .. }
    ) {
        return Ok(
            ProviderFailure::new(ProviderErrorKind::UnknownPermanent, error.to_string())
                .with_code(Some(STALE_PROVIDER_HOST.into()))
                .into(),
        );
    }
    crate::remote_send_error_base(error)
}

fn is_stale_host_error(error: &LLMError) -> bool {
    matches!(error, LLMError::ProviderResponseError(failure) if failure.code() == Some(STALE_PROVIDER_HOST))
}

fn provider_handler_error(handler: crate::RemoteProviderHostError) -> LLMError {
    let error = LLMError::from_payload(handler.to_payload());
    match error {
        LLMError::ProviderResponseError(failure) if failure.code() == Some(STALE_PROVIDER_HOST) => {
            // Only the actor transport, not a handler that already ran, can
            // certify that an attempt missed the old host.
            LLMError::ProviderResponseError(Box::new((*failure).with_code(None)))
        }
        error => error,
    }
}

/// Map a failed provider ask; see [`sharing_error`] for `idempotent`.
fn provider_ask_error(
    error: SharingAskError<crate::RemoteProviderHostError>,
    idempotent: bool,
) -> LLMError {
    match error {
        SharingAskError::Sharing(error) => sharing_error(error, idempotent),
        SharingAskError::Actor(error) => match provider_dispatch_error(error) {
            Ok(error) => error,
            Err(handler) => provider_handler_error(handler),
        },
    }
}

/// Map a failed outbound sharing exchange to the provider-pipeline error.
///
/// `idempotent` marks the contract handshake. Such a call runs no inference, and
/// making it again is safe: if the host is still loading the model the repeat
/// waits for that load, and once it is resident the repeat answers at once. A
/// reply that never arrived — a timeout, a connection lost in flight or a stream
/// the host dropped — therefore stays a retryable transport failure. A request that may have run an
/// inference must not be re-dispatched with a fresh attempt id after an
/// ambiguous failure, so only a failed dial (which sent nothing) is retryable
/// there; every other outcome is reported as a permanent provider failure.
fn sharing_error(error: SharingCallError, idempotent: bool) -> LLMError {
    use libp2p::request_response::OutboundFailure;
    use querymt::error::{ProviderErrorKind, ProviderFailure, TransportErrorKind};
    // A failed dial sent nothing, so the request may be made again. On an
    // idempotent handshake the connection outcomes are retryable too: nothing
    // was inferred and no state changed on the peer.
    let retryable_transport = match error {
        SharingCallError::Transport(OutboundFailure::DialFailure) => {
            Some(TransportErrorKind::ConnectionRefused)
        }
        SharingCallError::Transport(OutboundFailure::Timeout) if idempotent => {
            Some(TransportErrorKind::Timeout)
        }
        SharingCallError::Transport(OutboundFailure::ConnectionClosed) if idempotent => {
            Some(TransportErrorKind::ConnectionClosed)
        }
        // The host drops the stream when its own budget runs out first, which
        // the caller sees as an I/O failure of the stream (pinned by
        // `sharing_wire_expiry_drops_handler_and_reclaims_slot`).
        SharingCallError::Transport(OutboundFailure::Io(_)) if idempotent => {
            Some(TransportErrorKind::ConnectionReset)
        }
        _ => None,
    };
    if let Some(kind) = retryable_transport {
        return LLMError::Transport {
            kind,
            message: error.to_string(),
        };
    }
    let (kind, code) = match error {
        SharingCallError::Rejected(SharingRejection::Denied | SharingRejection::Changed) => {
            (ProviderErrorKind::Authentication, "mesh_access_denied")
        }
        SharingCallError::UnsupportedProtocol
        | SharingCallError::Rejected(SharingRejection::UnsupportedOperation) => (
            ProviderErrorKind::UnsupportedOperation,
            "mesh_access_incompatible",
        ),
        _ => (
            ProviderErrorKind::UnknownPermanent,
            "mesh_access_unavailable",
        ),
    };
    // An ambiguous v1 failure must not re-dispatch with a fresh attempt ID.
    ProviderFailure::new(kind, error.to_string())
        .with_code(Some(code.into()))
        .into()
}

#[derive(Clone)]
pub struct KameoMeshClientTransport {
    mesh: MeshHandle,
    /// How long a control call may wait for the host to take it up. The reply
    /// of a call that cannot start a model load is bounded by it too.
    control_timeout: Duration,
}

impl KameoMeshClientTransport {
    const STREAM_ROUTER_TIMEOUT: Duration = Duration::from_secs(10);
    const PROVIDER_CONTROL_TIMEOUT: Duration = Duration::from_secs(10);
    const PROVIDER_CHAT_REPLY_TIMEOUT: Duration = Duration::from_secs(600);

    pub fn new(mesh: MeshHandle) -> Self {
        Self {
            mesh,
            control_timeout: Self::PROVIDER_CONTROL_TIMEOUT,
        }
    }

    /// A transport whose control calls wait `control_timeout` for the host.
    #[cfg(test)]
    fn with_control_timeout(mut self, control_timeout: Duration) -> Self {
        self.control_timeout = control_timeout;
        self
    }

    /// How long the reply to a call that may load a model on the host can take.
    ///
    /// The host builds the provider while it answers the contract handshake and
    /// the start of a stream, and a model that is not resident is loaded first:
    /// it can take minutes, far longer than [`Self::PROVIDER_CONTROL_TIMEOUT`].
    /// A reply that late would otherwise be dropped while the host keeps
    /// loading, and only a later request, finding the model resident, would
    /// succeed. The budget is the node's `request_timeout`: the wire gives up
    /// after it and the host shortens its work to what the caller sends, so
    /// asking for more would change nothing. Only the reply may take this long;
    /// the wait for the host to take the call up stays at the control timeout.
    fn load_timeout(&self) -> Duration {
        self.mesh.request_timeout().max(self.control_timeout)
    }

    fn provider_host_cache()
    -> &'static RwLock<HashMap<String, kameo::actor::RemoteActorRef<ProviderHostActor>>> {
        PROVIDER_HOST_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
    }

    fn stream_router_cache() -> &'static StreamRouters {
        STREAM_ROUTER_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
    }

    pub fn peer_id(&self) -> PeerId {
        *self.mesh.peer_id()
    }

    pub fn stream_reconnect_grace(&self) -> Duration {
        self.mesh.stream_reconnect_grace()
    }

    pub fn is_peer_alive(&self, peer_id: &PeerId) -> bool {
        self.mesh.is_peer_alive(peer_id)
    }

    pub fn best_scope_for_peer(&self, peer_id: &PeerId) -> Option<MeshScopeId> {
        self.mesh
            .best_route_for_peer(peer_id)
            .map(|route| route.scope)
    }

    async fn invalidate_cached_provider_host(&self, target_locator: &str) {
        Self::provider_host_cache()
            .write()
            .await
            .remove(target_locator);
    }

    async fn lookup_provider_host(
        &self,
        target_locator: &str,
    ) -> Result<kameo::actor::RemoteActorRef<ProviderHostActor>, LLMError> {
        let expected_peer = provider_host_peer(target_locator)?;
        if let Some(cached) = Self::provider_host_cache()
            .read()
            .await
            .get(target_locator)
            .cloned()
        {
            require_provider_host_peer(expected_peer, cached.id().peer_id())?;
            tracing::Span::current().record("cache_hit", true);
            tracing::Span::current().record("found", true);
            tracing::Span::current().record("lookup_ms", 0_u64);
            return Ok(cached);
        }

        tracing::Span::current().record("cache_hit", false);
        let lookup_start = std::time::Instant::now();
        let result = self
            .mesh
            .lookup_actor::<ProviderHostActor>(target_locator)
            .await
            .map_err(|e| {
                LLMError::ProviderError(format!(
                    "MeshChatProvider: actor lookup for '{}' failed: {}",
                    target_locator, e
                ))
            })?
            .ok_or_else(|| {
                LLMError::ProviderError(format!(
                    "MeshChatProvider: provider host '{}' not found (is the node online?)",
                    target_locator
                ))
            })
            .and_then(|actor| {
                require_provider_host_peer(expected_peer, actor.id().peer_id())?;
                Ok(actor)
            });
        tracing::Span::current().record("lookup_ms", lookup_start.elapsed().as_millis() as u64);
        tracing::Span::current().record("found", result.is_ok());
        if let Ok(actor_ref) = &result {
            Self::provider_host_cache()
                .write()
                .await
                .insert(target_locator.to_string(), actor_ref.clone());
        }
        result
    }

    async fn stream_control<M, R>(
        &self,
        host: &kameo::actor::RemoteActorRef<ProviderHostActor>,
        message: &M,
    ) -> Result<R, LLMError>
    where
        ProviderHostActor: kameo::remote::RemoteMessage<M> + kameo::message::Message<M, Reply = R>,
        M: serde::Serialize + Send + Sync + 'static,
        R: kameo::reply::Reply<Ok = R, Error = kameo::error::Infallible>
            + serde::de::DeserializeOwned,
    {
        let timeout = self.control_timeout;
        ask(&self.mesh, host, message, timeout, timeout)
            .await
            .map_err(|error| provider_ask_error(error, false))
    }

    async fn get_or_create_stream_router(
        &self,
        session_id: &str,
        host: PeerId,
    ) -> kameo::actor::ActorRef<ProviderStreamRouterActor> {
        let ingress = self.mesh.inbound_router();
        let key = (self.peer_id(), host, session_id.to_owned());
        let mut routers = Self::stream_router_cache().write().await;
        // A runtime restarted with the same identity has a new inbound router:
        // a router registered on the old one would never receive the relay.
        if let Some((actor, registered_on)) = routers.get(&key) {
            if std::ptr::eq(registered_on.as_ptr(), Arc::as_ptr(ingress)) {
                return actor.clone();
            }
            if let Some(old) = registered_on.upgrade() {
                old.withdraw_actor(actor.id());
            }
            actor.kill();
        }
        let router = ProviderStreamRouterActor::new(None, None);
        let prepared =
            ProviderStreamRouterActor::prepare().reply_timeout(Self::STREAM_ROUTER_TIMEOUT);
        let actor = prepared.actor_ref().clone();
        crate::provider_stream_router::register_peer_relay(ingress, actor.id(), &actor, host);
        prepared.spawn(router);
        routers.insert(key, (actor.clone(), Arc::downgrade(ingress)));
        actor
    }
}

#[async_trait]
impl RemoteProviderClientTransport for KameoMeshClientTransport {
    type HostRef = kameo::actor::RemoteActorRef<ProviderHostActor>;
    type RouterRef = kameo::actor::ActorRef<ProviderStreamRouterActor>;
    type RemoteRouterRef = kameo::actor::RemoteActorRef<ProviderStreamRouterActor>;

    async fn local_peer_id_display(&self) -> String {
        self.peer_id().to_string()
    }

    async fn target_peer_id_display(&self, target_locator: &str) -> String {
        target_locator
            .rsplit("::peer::")
            .next()
            .unwrap_or("unknown-peer")
            .to_string()
    }

    async fn invalidate_cached_host(&self, target_locator: &str) {
        self.invalidate_cached_provider_host(target_locator).await;
    }

    fn is_stale_host(&self, error: &LLMError) -> bool {
        is_stale_host_error(error)
    }

    fn retry_dispatch(&self, error: &LLMError, _fallback: bool) -> bool {
        // ConnectionClosed does not prove that a request missed its handler.
        self.is_stale_host(error)
    }

    async fn lookup_host(&self, target_locator: &str) -> Result<Self::HostRef, LLMError> {
        self.lookup_provider_host(target_locator).await
    }

    async fn get_contract_info(
        &self,
        host: &Self::HostRef,
        request: GetProviderContractInfo,
    ) -> Result<ProviderContractInfo, LLMError> {
        // The host builds the provider to answer, which may load a model that
        // is not resident, so the reply gets the load budget. The handshake runs
        // no inference and a repeat finds the model already loading or loaded,
        // so a reply that never arrives stays a retryable transport failure.
        ask(
            &self.mesh,
            host,
            &request,
            self.control_timeout,
            self.load_timeout(),
        )
        .await
        .map_err(|error| provider_ask_error(error, true))
    }

    async fn prepare_stream_router(
        &self,
        host: &Self::HostRef,
        session_id: &str,
        request_id: &str,
        consumer_tx: mpsc::UnboundedSender<StreamRelayMessage>,
    ) -> Result<(Self::RouterRef, Self::RemoteRouterRef), LLMError> {
        let peer = host
            .id()
            .peer_id()
            .copied()
            .ok_or_else(|| sharing_error(SharingCallError::Unavailable, false))?;
        let router = self.get_or_create_stream_router(session_id, peer).await;
        router
            .ask(RegisterRequest {
                request_id: request_id.to_string(),
            })
            .mailbox_timeout(Self::STREAM_ROUTER_TIMEOUT)
            .send()
            .await
            .map_err(|e| {
                LLMError::ProviderError(format!("failed to register stream request: {}", e))
            })?;
        router
            .ask(AttachStreamConsumer {
                request_id: request_id.to_string(),
                consumer_tx,
            })
            .mailbox_timeout(Self::STREAM_ROUTER_TIMEOUT)
            .send()
            .await
            .map_err(|e| {
                LLMError::ProviderError(format!("failed to attach stream consumer: {}", e))
            })?;
        let remote = router.clone().into_remote_ref().await;
        Ok((router, remote))
    }

    async fn send_chat_request(
        &self,
        host: &Self::HostRef,
        request: &crate::ProviderChatRequest,
    ) -> Result<crate::ProviderChatResponse, LLMError> {
        let control_timeout = self.control_timeout;
        let reply_timeout = Self::PROVIDER_CHAT_REPLY_TIMEOUT;
        ask(
            &self.mesh,
            host,
            &MeteredChat {
                request_id: uuid::Uuid::now_v7(),
                request: request.clone(),
            },
            control_timeout,
            reply_timeout,
        )
        .await
        .map_err(|error| provider_ask_error(error, false))
    }

    async fn send_stream_request(
        &self,
        host: &Self::HostRef,
        request: GenericProviderStreamRequest<Self::RemoteRouterRef>,
    ) -> Result<(), LLMError> {
        // The host builds the provider before it accepts the stream, and a model
        // another request evicted since the handshake is loaded again first.
        // Opening a stream is not repeated after an ambiguous failure.
        ask(
            &self.mesh,
            host,
            &request,
            self.control_timeout,
            self.load_timeout(),
        )
        .await
        .map_err(|error| provider_ask_error(error, false))
    }

    async fn cancel_stream(
        &self,
        host: &Self::HostRef,
        request: CancelProviderStreamRequest,
    ) -> Result<(), LLMError> {
        self.stream_control(host, &request).await.map(|_| ())
    }

    async fn renew_stream_lease(
        &self,
        host: &Self::HostRef,
        session_id: &str,
        request_id: &str,
        lease_ttl_secs: u64,
    ) -> Result<bool, LLMError> {
        let request = crate::RenewProviderStreamLease {
            session_id: session_id.to_string(),
            request_id: request_id.to_string(),
            lease_ttl_secs,
        };
        self.stream_control(host, &request).await
    }

    async fn get_stream_status(
        &self,
        host: &Self::HostRef,
        request: GetProviderStreamStatus,
    ) -> Result<Option<ProviderStreamStatus>, LLMError> {
        self.stream_control(host, &request).await
    }

    async fn is_target_peer_alive(&self, target_locator: &str) -> bool {
        target_locator
            .rsplit("::peer::")
            .next()
            .and_then(|s| s.parse::<PeerId>().ok())
            .is_some_and(|peer_id| self.is_peer_alive(&peer_id))
    }

    fn stream_reconnect_grace(&self) -> Duration {
        self.stream_reconnect_grace()
    }
}

#[derive(Clone)]
pub struct MeshChatProvider {
    inner: RemoteChatProvider<KameoMeshClientTransport>,
}

impl MeshChatProvider {
    fn rebuild_with_config(&mut self, config: RemoteProviderClientConfig) {
        let core = RemoteProviderClientCore::new(self.inner.core().transport().clone(), config);
        self.inner = RemoteChatProvider::new(core);
    }

    pub fn new(mesh: &MeshHandle, target_node_id: &str, provider_name: &str, model: &str) -> Self {
        let peer_id = target_node_id.parse::<PeerId>().ok();
        let adapter = KameoMeshClientTransport::new(mesh.clone());
        let target_scope = peer_id
            .as_ref()
            .and_then(|pid| adapter.best_scope_for_peer(pid))
            .unwrap_or(MeshScopeId::lan_default());

        let client = RemoteProviderClientConfig::new(
            scoped_provider_host(&target_scope, &target_node_id),
            provider_name,
            model,
        );
        let core = RemoteProviderClientCore::new(Arc::new(adapter), client);

        Self {
            inner: RemoteChatProvider::new(core),
        }
    }

    pub fn from_node_id(
        mesh: &MeshHandle,
        target_node_id: &NodeId,
        provider_name: &str,
        model: &str,
    ) -> Self {
        Self::new(mesh, &target_node_id.to_string(), provider_name, model)
    }

    /// Resolve the remote provider's capabilities and generation defaults before use.
    pub async fn negotiate_contract(&self) -> Result<crate::ProviderContractInfo, LLMError> {
        self.inner.core().negotiate_contract().await
    }

    pub fn with_params(mut self, params: Option<serde_json::Value>) -> Self {
        let config = self.inner.core().config().clone().with_params(params);
        self.rebuild_with_config(config);
        self
    }

    /// Lend the pass issuer's access on the target node to this node for these
    /// requests. See [`crate::ModelPass`].
    pub fn with_pass(mut self, pass: Option<crate::ModelPass>) -> Self {
        let config = self.inner.core().config().clone().with_pass(pass);
        self.rebuild_with_config(config);
        self
    }

    pub fn with_stream_controls(
        mut self,
        heartbeat_interval_secs: u64,
        lease_ttl_secs: u64,
    ) -> Self {
        let config = self
            .inner
            .core()
            .config()
            .clone()
            .with_stream_controls(heartbeat_interval_secs, lease_ttl_secs);
        self.rebuild_with_config(config);
        self
    }

    pub async fn cancel_remote_stream(
        &self,
        session_id: &str,
        request_id: Option<&str>,
        reason: Option<&str>,
    ) -> Result<(), LLMError> {
        self.inner
            .cancel_remote_stream(session_id, request_id, reason)
            .await
    }

    pub async fn get_remote_stream_status(
        &self,
        session_id: &str,
        request_id: Option<&str>,
    ) -> Option<ProviderStreamStatus> {
        self.inner
            .get_remote_stream_status(session_id, request_id)
            .await
    }
}

#[async_trait]
impl ChatProvider for MeshChatProvider {
    fn capabilities(&self) -> ChatCapabilities {
        self.inner.capabilities()
    }

    fn output_provenance(&self) -> Option<querymt::chat::ChatOutputProvenance> {
        self.inner.output_provenance()
    }

    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        self.inner.chat(call).await
    }

    async fn chat_stream(&self, call: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
        self.inner.chat_stream(call).await
    }
}

#[async_trait]
impl CompletionProvider for MeshChatProvider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
        self.inner.complete(req).await
    }
}

#[async_trait]
impl EmbeddingProvider for MeshChatProvider {
    async fn embed(&self, input: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        self.inner.embed(input).await
    }
}

impl LLMProvider for MeshChatProvider {}

#[tracing::instrument(
    name = "remote.mesh_provider.find_on_mesh",
    skip(mesh),
    fields(
        provider_name,
        peers_checked = tracing::field::Empty,
        found = tracing::field::Empty,
    )
)]
pub async fn find_provider_on_mesh(
    mesh: &MeshHandle,
    provider_name: &str,
    model: &str,
) -> Option<NodeId> {
    let mut peers_checked: u32 = 0;
    let mut candidates: Vec<(PeerId, NodeId)> = Vec::new();

    for scope in mesh.active_scopes() {
        let mut seen_catalog_peers = std::collections::HashSet::new();
        for peer_id in mesh.route_peer_ids() {
            let catalog_name = scoped_provider_catalog(&scope, &peer_id);
            let Ok(Some(catalog_ref)) = mesh
                .lookup_actor::<ProviderCatalogActor>(catalog_name)
                .await
            else {
                continue;
            };
            if !seen_catalog_peers.insert(peer_id) {
                continue;
            }

            peers_checked += 1;
            tracing::Span::current().record("peers_checked", peers_checked);

            let timeout = Duration::from_secs(10);
            let snapshot = match ask::<_, _, ProviderCatalogSnapshot, String>(
                mesh,
                &catalog_ref,
                &GetProviderCatalog,
                timeout,
                timeout,
            )
            .await
            {
                Ok(snapshot) => snapshot,
                Err(e) => {
                    log::debug!("find_provider_on_mesh: GetProviderCatalog failed: {}", e);
                    continue;
                }
            };

            if !snapshot.providers.iter().any(|entry| {
                entry.provider == provider_name && entry.model.as_deref() == Some(model)
            }) {
                continue;
            }

            if NodeId::parse(&snapshot.node.node_id).is_ok_and(|id| id.as_peer_id() == &peer_id) {
                candidates.push((peer_id, NodeId::from_peer_id(peer_id)));
            }
        }
    }

    candidates.sort_by_key(|(peer_id, node_id)| {
        let priority = mesh
            .best_route_for_peer(peer_id)
            .map(|route| route.priority)
            .unwrap_or(0);
        (std::cmp::Reverse(priority), node_id.to_string())
    });
    candidates.dedup_by(|a, b| a.0 == b.0);

    if let Some((peer_id, node_id)) = candidates.first() {
        log::info!(
            "find_provider_on_mesh: provider '{}' selected mesh peer '{}' ({}) (mesh fallback)",
            provider_name,
            peer_id,
            node_id
        );
        tracing::Span::current().record("found", true);
        return Some(node_id.clone());
    }

    tracing::Span::current().record("found", false);
    None
}

/// Release the stream receivers this node created for `session_id`'s provider
/// streams, for every provider host: the cache entries go, their relay routes
/// are withdrawn, and the receivers are stopped. A relay message for a
/// released receiver is refused as "actor not running", which ends the host's
/// relay. A later stream of the same session gets a new receiver. Receivers
/// of other sessions, and of provider calls that name no session, are kept.
///
/// Called when a session stops running on this node.
pub async fn release_session_stream_receivers(mesh: &MeshHandle, session_id: &str) {
    let local = *mesh.peer_id();
    let own_router = mesh.inbound_router().clone();
    let released = {
        // Holding the write lock keeps `get_or_create_stream_router` from
        // handing out a receiver that is being withdrawn.
        let mut routers = KameoMeshClientTransport::stream_router_cache()
            .write()
            .await;
        // A runtime restarted with the same identity shares the key: release
        // only receivers registered on this runtime's router (or on a router
        // that is gone), never the replacement runtime's.
        let keys: Vec<_> = routers
            .iter()
            .filter(|((peer, _, session), (_, registered_on))| {
                *peer == local
                    && session == session_id
                    && (std::ptr::eq(registered_on.as_ptr(), Arc::as_ptr(&own_router))
                        || registered_on.strong_count() == 0)
            })
            .map(|(key, _)| key.clone())
            .collect();
        let mut released = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some((actor, registered_on)) = routers.remove(&key) {
                if let Some(router) = registered_on.upgrade() {
                    router.withdraw_actor(actor.id());
                }
                actor.kill();
                released.push(actor);
            }
        }
        released
    };
    for actor in released {
        actor.wait_for_shutdown().await;
    }
}

/// The number of stream receivers cached for `session_id` on this node, for
/// tests.
#[doc(hidden)]
pub async fn session_stream_receiver_count(mesh: &MeshHandle, session_id: &str) -> usize {
    let local = *mesh.peer_id();
    KameoMeshClientTransport::stream_router_cache()
        .read()
        .await
        .keys()
        .filter(|(peer, _, session)| *peer == local && session == session_id)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_host_actor::tests::{
        RecordingBackend, RecordingProvider, init_local_actor_swarm,
    };
    use crate::{MeshTransportKind, MeshTransportMode, RouteTable, StaticCatalogBackend};
    use querymt::chat::GenerationOptions;
    use tokio::sync::broadcast;

    fn mesh_fixture() -> (MeshHandle, Arc<RouteTable>) {
        init_local_actor_swarm();
        mesh_fixture_with_commands(mpsc::unbounded_channel().0)
    }

    fn mesh_fixture_with_commands(
        commands: mpsc::UnboundedSender<crate::mesh_runtime_support::SwarmCommand>,
    ) -> (MeshHandle, Arc<RouteTable>) {
        // The node has the identity of the in-process actor swarm, so the actors
        // of these tests are its own: requests to them go to its own router.
        let peer = init_local_actor_swarm();
        let keypair = libp2p::identity::Keypair::generate_ed25519();
        let routes = Arc::new(RouteTable::new(Duration::from_secs(60)));
        let mesh = MeshHandle::new_for_test(
            peer,
            broadcast::channel(8).0,
            routes.clone(),
            "routing-fixture".into(),
            Default::default(),
            keypair,
            None,
            None,
            MeshTransportMode::Lan,
            commands,
            Duration::from_secs(5),
        );
        (mesh, routes)
    }

    #[tokio::test]
    async fn catalog_discovery_prefers_the_best_matching_route_without_a_node_manager() {
        let (mesh, routes) = mesh_fixture();
        mesh.grant_full_to_self().await;
        let scope = MeshScopeId::lan_default();
        let preferred = PeerId::random();
        let fallback = PeerId::random();
        let other_model = PeerId::random();
        let mut catalogs = Vec::new();
        for (peer, model, priority) in [
            (preferred, "demo", 20),
            (fallback, "demo", 10),
            (other_model, "other", 30),
        ] {
            routes.upsert_addrs(
                peer,
                MeshTransportKind::Lan,
                scope.clone(),
                [libp2p::Multiaddr::empty()],
                priority,
            );
            // Each peer's catalog is served through the node's router.
            let share = crate::provider_share::ProviderShare::new(
                Arc::new(RecordingBackend {
                    seen: Default::default(),
                }),
                Arc::new(StaticCatalogBackend::provider_model(
                    peer.to_string(),
                    None,
                    "fixture",
                    model,
                )),
            );
            share.install_guarded(&mesh);
            mesh.register_actor(
                share.provider_catalog().clone(),
                scoped_provider_catalog(&scope, &peer),
            )
            .await;
            catalogs.push(share);
        }

        assert_eq!(
            find_provider_on_mesh(&mesh, "fixture", "demo").await,
            Some(NodeId::from_peer_id(preferred))
        );
        assert!(
            find_provider_on_mesh(&mesh, "fixture", "never-advertised")
                .await
                .is_none()
        );
        drop(catalogs);
    }

    #[tokio::test]
    async fn provider_chat_failure_is_never_retried_or_resent() {
        use crate::mesh_ingress::SharingRequest;
        use crate::mesh_runtime_support::SwarmCommand;
        use kameo::actor::{ActorId, RemoteActorRef};
        use libp2p::request_response::OutboundFailure;

        init_local_actor_swarm();
        let peer = PeerId::random();
        let host: RemoteActorRef<ProviderHostActor> = rmp_serde::from_slice(
            &rmp_serde::to_vec(&(ActorId::new_with_peer_id(1, peer),)).unwrap(),
        )
        .unwrap();
        let (tx, mut commands) = mpsc::unbounded_channel();
        let (mesh, _) = mesh_fixture_with_commands(tx);
        let transport = KameoMeshClientTransport::new(mesh);
        let request = crate::ProviderChatRequest {
            provider: "fixture".into(),
            model: "demo".into(),
            messages: vec![],
            tools: None,
            params: None,
            item_aware_contract_version: None,
            options: None,
            pass: None,
        };
        use kameo::error::RemoteSendError;
        let actor_error = |error| provider_ask_error(SharingAskError::Actor(error), false);
        assert!(transport.retry_dispatch(&actor_error(RemoteSendError::ActorNotRunning), false));
        assert!(!transport.retry_dispatch(&actor_error(RemoteSendError::ActorStopped), true));
        assert!(!transport.retry_dispatch(
            &actor_error(RemoteSendError::UnknownMessage {
                actor_remote_id: "provider".into(),
                message_remote_id: "unsupported".into(),
            }),
            true
        ));
        let timeout = || SharingCallError::Transport(OutboundFailure::Timeout);
        let ((), ()) = tokio::join!(
            async {
                let error = transport
                    .send_chat_request(&host, &request)
                    .await
                    .unwrap_err();
                // No probe precedes the dispatch, so neither failure proves that
                // the host did not run the request: neither may be repeated. Only
                // a failed dial, which sends nothing, is retryable (see
                // `only_a_failed_dial_is_a_retryable_provider_failure`).
                assert!(!error.is_retryable());
                assert!(!transport.retry_dispatch(&error, true));
                let error = transport
                    .send_chat_request(&host, &request)
                    .await
                    .unwrap_err();
                assert!(!error.is_retryable());
                assert!(!transport.retry_dispatch(&error, true));
            },
            async {
                // Each chat is one request: nothing is probed or retried in another format.
                for (n, result) in [Err(SharingCallError::Unavailable), Err(timeout())]
                    .into_iter()
                    .enumerate()
                {
                    let Ok(Some(SwarmCommand::Sharing {
                        request: SharingRequest::Actor(_),
                        tx,
                        ..
                    })) = tokio::time::timeout(Duration::from_secs(5), commands.recv()).await
                    else {
                        panic!("expected dispatch {n}")
                    };
                    tx.send(result).unwrap();
                }
            },
        );
        assert!(
            commands.try_recv().is_err(),
            "no request is sent after the two chats"
        );
    }

    #[test]
    fn only_a_failed_dial_is_a_retryable_provider_failure() {
        use libp2p::request_response::OutboundFailure;
        // A request that may have run an inference: only a failed dial (which
        // sent nothing) is retryable.
        assert!(
            sharing_error(
                SharingCallError::Transport(OutboundFailure::DialFailure),
                false
            )
            .is_retryable()
        );
        for failure in [OutboundFailure::Timeout, OutboundFailure::ConnectionClosed] {
            let error = sharing_error(SharingCallError::Transport(failure), false);
            assert!(!error.is_retryable());
            // Reported as a permanent provider failure, not an access problem.
            assert!(matches!(error, LLMError::ProviderResponseError(_)));
        }
        assert!(!sharing_error(SharingCallError::Unavailable, false).is_retryable());
    }

    #[test]
    fn an_idempotent_handshake_keeps_connection_failures_retryable() {
        use libp2p::request_response::OutboundFailure;
        use querymt::error::TransportErrorKind;
        // A read-only contract probe: a timeout or a lost connection changed
        // nothing on the peer, so it stays a retryable transport failure rather
        // than a permanent access error.
        let timeout = sharing_error(SharingCallError::Transport(OutboundFailure::Timeout), true);
        assert!(timeout.is_retryable());
        assert!(matches!(
            timeout,
            LLMError::Transport {
                kind: TransportErrorKind::Timeout,
                ..
            }
        ));
        let closed = sharing_error(
            SharingCallError::Transport(OutboundFailure::ConnectionClosed),
            true,
        );
        assert!(closed.is_retryable());
        assert!(matches!(
            closed,
            LLMError::Transport {
                kind: TransportErrorKind::ConnectionClosed,
                ..
            }
        ));
        // The host gave up on a load that outlasted its own budget.
        let reset = sharing_error(
            SharingCallError::Transport(OutboundFailure::Io(std::io::Error::from(
                std::io::ErrorKind::UnexpectedEof,
            ))),
            true,
        );
        assert!(reset.is_retryable());
        assert!(matches!(
            reset,
            LLMError::Transport {
                kind: TransportErrorKind::ConnectionReset,
                ..
            }
        ));
        // ... but a request that may have run an inference is not made again.
        let inferred = sharing_error(
            SharingCallError::Transport(OutboundFailure::Io(std::io::Error::from(
                std::io::ErrorKind::UnexpectedEof,
            ))),
            false,
        );
        assert!(!inferred.is_retryable());
        // A failed dial is still retryable, and an access denial stays permanent.
        assert!(
            sharing_error(
                SharingCallError::Transport(OutboundFailure::DialFailure),
                true
            )
            .is_retryable()
        );
        let denied = sharing_error(SharingCallError::Rejected(SharingRejection::Denied), true);
        assert!(!denied.is_retryable());
    }

    #[test]
    fn provider_host_selection_requires_the_locators_peer() {
        let selected = PeerId::random();
        let locator = scoped_provider_host(&MeshScopeId::lan_default(), &selected);
        let expected = provider_host_peer(&locator).unwrap();
        assert!(require_provider_host_peer(expected, Some(&selected)).is_ok());
        assert!(require_provider_host_peer(expected, Some(&PeerId::random())).is_err());
        assert!(require_provider_host_peer(expected, None).is_err());
    }

    #[tokio::test]
    async fn mesh_chat_uses_the_targets_scope_and_forwards_generation_options() {
        let (mesh, routes) = mesh_fixture();
        mesh.grant_full_to_self().await;
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        // The host is served through the node's own router, as a shared provider is.
        let share = crate::provider_share::ProviderShare::new(
            Arc::new(RecordingBackend { seen: seen.clone() }),
            Arc::new(StaticCatalogBackend::provider_model(
                mesh.peer_id().to_string(),
                None,
                "fixture",
                "demo",
            )),
        );
        share.install_guarded(&mesh);
        let host = share.provider_host().clone();
        let target = NodeId::from_peer_id(*host.id().peer_id().unwrap());
        let scope = MeshScopeId::Iroh {
            mesh_id: "fixture-mesh".into(),
        };
        routes.upsert_addrs(
            *target.as_peer_id(),
            MeshTransportKind::Iroh,
            scope.clone(),
            [libp2p::Multiaddr::empty()],
            20,
        );
        let locator = scoped_provider_host(&scope, &target.to_string());
        mesh.register_actor(host.clone(), &locator).await;

        let provider = MeshChatProvider::from_node_id(&mesh, &target, "fixture", "demo")
            .with_stream_controls(7, 33);
        assert!(provider.capabilities().streaming);
        let options = GenerationOptions::NONE.with_max_tokens(123);
        provider
            .chat(&ChatCall::new(&[]).options(options))
            .await
            .expect("chat routed to the scoped fixture host");
        assert_eq!(seen.lock().as_slice(), &[options]);
        let core = provider.inner.core();
        assert_eq!(core.config().heartbeat_interval_secs, 7);
        assert_eq!(core.config().lease_ttl_secs, 33);
        assert!(
            !provider.capabilities().streaming,
            "the negotiated host only supports chat"
        );
        assert_eq!(provider.output_provenance(), None);
        assert!(
            provider
                .get_remote_stream_status("missing-session", None)
                .await
                .is_none()
        );
        assert_eq!(
            core.transport()
                .lookup_provider_host(&locator)
                .await
                .unwrap()
                .id(),
            host.id()
        );
        core.transport()
            .invalidate_cached_provider_host(&locator)
            .await;
        assert!(
            !KameoMeshClientTransport::provider_host_cache()
                .read()
                .await
                .contains_key(&locator)
        );
    }

    #[tokio::test]
    async fn unregistered_provider_host_error_names_the_lan_locator() {
        let (mesh, _) = mesh_fixture();
        let target = NodeId::from_peer_id(PeerId::random());
        let provider = MeshChatProvider::from_node_id(&mesh, &target, "fixture", "demo");
        let locator = scoped_provider_host(&MeshScopeId::lan_default(), &target);
        let error = provider.chat(&ChatCall::new(&[])).await.unwrap_err();
        assert!(
            matches!(error, LLMError::ProviderError(message) if message.contains(&locator) && message.contains("not found"))
        );
    }

    /// A node whose provider host builds its provider in `delay`, standing in
    /// for a model that is not resident yet, and whose sharing wire allows
    /// `request_timeout`. Returns a transport with the given control timeout, the
    /// host to ask and the number of builds the host has run.
    async fn cold_host(
        delay: Duration,
        request_timeout: Duration,
        control_timeout: Duration,
    ) -> (
        KameoMeshClientTransport,
        <KameoMeshClientTransport as RemoteProviderClientTransport>::HostRef,
        Arc<parking_lot::Mutex<usize>>,
    ) {
        let (mesh, routes) = mesh_fixture();
        let mesh = mesh.with_request_timeout_for_test(request_timeout);
        mesh.grant_full_to_self().await;
        let builds = Arc::new(parking_lot::Mutex::new(0usize));
        let backend = Arc::new(SlowContractBackend {
            delay,
            seen: Arc::clone(&builds),
        });
        let share = crate::provider_share::ProviderShare::new(
            backend,
            Arc::new(StaticCatalogBackend::provider_model(
                mesh.peer_id().to_string(),
                None,
                "fixture",
                "demo",
            )),
        );
        share.install_guarded(&mesh);
        let host = share.provider_host().clone();
        let target = NodeId::from_peer_id(*host.id().peer_id().unwrap());
        let scope = MeshScopeId::lan_default();
        routes.upsert_addrs(
            *target.as_peer_id(),
            MeshTransportKind::Lan,
            scope.clone(),
            [libp2p::Multiaddr::empty()],
            20,
        );
        let locator = scoped_provider_host(&scope, &target.to_string());
        mesh.register_actor(host.clone(), &locator).await;

        let transport = KameoMeshClientTransport::new(mesh).with_control_timeout(control_timeout);
        let host = transport.lookup_host(&locator).await.expect("host");
        (transport, host, builds)
    }

    fn contract_request() -> GetProviderContractInfo {
        GetProviderContractInfo {
            provider: "fixture".into(),
            model: "demo".into(),
            params: None,
            pass: None,
        }
    }

    /// The contract handshake builds the provider, which may load a model that
    /// is not resident yet. The load takes far longer than the control timeout,
    /// and the handshake must still be answered: with the control timeout as its
    /// reply bound it would fail while the host keeps loading.
    #[tokio::test]
    async fn contract_handshake_waits_out_a_cold_model_load() {
        let (transport, host, builds) = cold_host(
            Duration::from_millis(400),
            Duration::from_secs(30),
            Duration::from_millis(50),
        )
        .await;
        let info = transport
            .get_contract_info(&host, contract_request())
            .await
            .expect("a load longer than the control timeout is waited out");
        assert_eq!(
            info.protocol_version,
            Some(crate::provider_protocol::MESH_PROTOCOL_VERSION)
        );
        assert_eq!(*builds.lock(), 1, "the slow build ran once");
    }

    /// Starting a stream builds the provider again on the host: a model another
    /// request evicted since the handshake is loaded first. That load is waited
    /// out too, and the stream is accepted once the model is up.
    #[tokio::test]
    async fn stream_start_waits_out_a_cold_model_load() {
        let (transport, host, builds) = cold_host(
            Duration::from_millis(400),
            Duration::from_secs(30),
            Duration::from_millis(50),
        )
        .await;
        let (consumer_tx, _consumer_rx) = mpsc::unbounded_channel();
        let request_id = uuid::Uuid::now_v7().to_string();
        let (_router, remote_router) = transport
            .prepare_stream_router(&host, "cold-stream", &request_id, consumer_tx)
            .await
            .expect("stream router");
        let request = GenericProviderStreamRequest {
            provider: "fixture".into(),
            model: "demo".into(),
            messages: Vec::new(),
            tools: None,
            session_id: "cold-stream".into(),
            request_id,
            stream_router_ref: remote_router,
            reconnect_grace_secs: 5,
            heartbeat_interval_secs: crate::provider_protocol::default_stream_heartbeat_secs(),
            lease_ttl_secs: crate::provider_protocol::default_stream_lease_ttl_secs(),
            params: None,
            item_aware_contract_version: None,
            options: None,
            pass: None,
        };
        transport
            .send_stream_request(&host, request)
            .await
            .expect("a load longer than the control timeout is waited out");
        assert_eq!(*builds.lock(), 1, "the slow build ran once");
    }

    /// A load longer than the node's whole wire budget is not waited for: the
    /// failure is retryable, because the handshake changed nothing on the host.
    #[tokio::test]
    async fn a_load_past_the_wire_budget_is_a_retryable_failure() {
        let (transport, host, _) = cold_host(
            Duration::from_secs(5),
            Duration::from_millis(200),
            Duration::from_millis(50),
        )
        .await;
        let error = transport
            .get_contract_info(&host, contract_request())
            .await
            .expect_err("the load outlasts the budget");
        assert!(error.is_retryable(), "{error:?}");
        assert!(matches!(
            error,
            LLMError::Transport {
                kind: querymt::error::TransportErrorKind::Timeout,
                ..
            }
        ));
    }

    /// The reply budget of a call that may load a model is the node's wire
    /// budget, and is never shorter than the control timeout.
    #[tokio::test]
    async fn the_load_budget_is_the_wire_budget() {
        let (mesh, _) = mesh_fixture();
        let mesh = mesh.with_request_timeout_for_test(Duration::from_secs(42));
        let transport = KameoMeshClientTransport::new(mesh.clone());
        assert_eq!(transport.load_timeout(), Duration::from_secs(42));
        assert_eq!(transport.mesh.request_timeout(), Duration::from_secs(42));
        let short = KameoMeshClientTransport::new(
            mesh.with_request_timeout_for_test(Duration::from_secs(1)),
        )
        .with_control_timeout(Duration::from_secs(10));
        assert_eq!(short.load_timeout(), Duration::from_secs(10));
    }

    /// A mesh with an in-memory policy, so receivers register relay routes.
    fn guarded_mesh_fixture() -> (MeshHandle, tempfile::TempDir) {
        let (mesh, _) = mesh_fixture();
        (mesh, tempfile::tempdir().unwrap())
    }

    async fn receiver(
        transport: &KameoMeshClientTransport,
        session_id: &str,
        host: PeerId,
    ) -> kameo::actor::ActorRef<ProviderStreamRouterActor> {
        transport
            .get_or_create_stream_router(session_id, host)
            .await
    }

    fn relay_routes(
        mesh: &MeshHandle,
        actor: &kameo::actor::ActorRef<ProviderStreamRouterActor>,
    ) -> usize {
        mesh.inbound_router().registered_messages(actor.id()).len()
    }

    #[tokio::test]
    async fn session_stops_after_its_streams_ended() {
        use crate::mesh_ingress::MeshIngress;
        use kameo::error::RemoteSendError;
        use kameo::remote::messaging::{SwarmRequest, SwarmResponse};

        let (mesh, _dir) = guarded_mesh_fixture();
        let transport = KameoMeshClientTransport::new(mesh.clone());
        let host = PeerId::random();
        let first = receiver(&transport, "stopping", host).await;
        let second = receiver(&transport, "stopping", PeerId::random()).await;
        assert_eq!(session_stream_receiver_count(&mesh, "stopping").await, 2);
        assert_eq!(relay_routes(&mesh, &first), 1);

        release_session_stream_receivers(&mesh, "stopping").await;
        assert_eq!(session_stream_receiver_count(&mesh, "stopping").await, 0);
        assert!(!first.is_alive() && !second.is_alive());
        assert_eq!(relay_routes(&mesh, &first), 0);

        let store = mesh.quota_store();
        let key = crate::peer_access::PeerGrantKey {
            host: NodeId::from_peer_id(*mesh.peer_id()),
            peer: NodeId::from_peer_id(host),
        };
        let initial = store.grant(&key).await.unwrap();
        store
            .replace_grant(&key, initial.revision, crate::peer_access::PeerGrant::Full)
            .await
            .unwrap();

        // A relay message for the released receiver is refused as "actor not running".
        let relay = SwarmRequest::Ask {
            actor_id: kameo::actor::ActorId::new_with_peer_id(
                first.id().sequence_id(),
                *mesh.peer_id(),
            ),
            actor_remote_id: <ProviderStreamRouterActor as kameo::remote::RemoteActor>::REMOTE_ID
                .into(),
            message_remote_id: <ProviderStreamRouterActor as kameo::remote::RemoteMessage<
                crate::RoutedStreamRelayMessage,
            >>::REMOTE_ID
                .into(),
            payload: rmp_serde::to_vec_named(&crate::RoutedStreamRelayMessage {
                request_id: "gone".into(),
                message: StreamRelayMessage::Heartbeat {
                    phase: crate::ProviderStreamPhase::Streaming,
                    elapsed_ms: 0,
                    idle_ms: 0,
                    chunk_count: 0,
                },
                seq: None,
            })
            .unwrap(),
            mailbox_timeout: None,
            reply_timeout: None,
            immediate: false,
        };
        let reply = mesh.inbound_router().handle_v1(host, relay).await;
        assert!(
            matches!(
                reply,
                Ok(SwarmResponse::Ask(Err(RemoteSendError::ActorNotRunning)))
            ),
            "{reply:?}"
        );
    }

    #[tokio::test]
    async fn session_loaded_again_after_it_stopped() {
        let (mesh, _dir) = guarded_mesh_fixture();
        let transport = KameoMeshClientTransport::new(mesh.clone());
        let host = PeerId::random();
        let old = receiver(&transport, "reloaded", host).await;
        release_session_stream_receivers(&mesh, "reloaded").await;

        let new = receiver(&transport, "reloaded", host).await;
        assert_ne!(
            new.id(),
            old.id(),
            "a new receiver serves the loaded session"
        );
        assert!(new.is_alive());
        assert_eq!(relay_routes(&mesh, &new), 1);
        assert_eq!(session_stream_receiver_count(&mesh, "reloaded").await, 1);
        release_session_stream_receivers(&mesh, "reloaded").await;
    }

    #[tokio::test]
    async fn runtime_restarted_with_the_same_identity_gets_a_new_receiver() {
        let (before, _dir) = guarded_mesh_fixture();
        let host = PeerId::random();
        let old = receiver(
            &KameoMeshClientTransport::new(before.clone()),
            "restart",
            host,
        )
        .await;
        // Same identity, new runtime: a new inbound router.
        let (after, _dir) = guarded_mesh_fixture();
        assert_eq!(before.peer_id(), after.peer_id());
        let new = receiver(
            &KameoMeshClientTransport::new(after.clone()),
            "restart",
            host,
        )
        .await;
        assert_ne!(new.id(), old.id());
        assert_eq!(relay_routes(&after, &new), 1);
        assert_eq!(
            relay_routes(&before, &old),
            0,
            "the old receiver is withdrawn"
        );
        old.wait_for_shutdown().await;
        assert!(!old.is_alive());
        // A late cleanup by the old runtime keeps the replacement's receiver.
        release_session_stream_receivers(&before, "restart").await;
        assert!(new.is_alive());
        assert_eq!(relay_routes(&after, &new), 1);
        assert_eq!(session_stream_receiver_count(&after, "restart").await, 1);
        release_session_stream_receivers(&after, "restart").await;
        assert!(!new.is_alive());
    }

    #[tokio::test]
    async fn another_session_keeps_its_stream() {
        let (mesh, _dir) = guarded_mesh_fixture();
        let transport = KameoMeshClientTransport::new(mesh.clone());
        let host = PeerId::random();
        let stopped = receiver(&transport, "stopped", host).await;
        let other = receiver(&transport, "running", host).await;

        release_session_stream_receivers(&mesh, "stopped").await;
        assert!(!stopped.is_alive());
        assert!(other.is_alive());
        assert_eq!(relay_routes(&mesh, &other), 1);
        assert_eq!(session_stream_receiver_count(&mesh, "running").await, 1);
        release_session_stream_receivers(&mesh, "running").await;
    }

    #[tokio::test]
    async fn provider_call_outside_a_session() {
        let (mesh, _dir) = guarded_mesh_fixture();
        let transport = KameoMeshClientTransport::new(mesh.clone());
        let host = PeerId::random();
        let unnamed = ["standalone", "unknown-session"];
        let mut kept = Vec::new();
        for name in unnamed {
            kept.push(receiver(&transport, name, host).await);
        }
        let stopped = receiver(&transport, "a-session", host).await;

        release_session_stream_receivers(&mesh, "a-session").await;
        assert!(!stopped.is_alive());
        for (name, actor) in unnamed.into_iter().zip(&kept) {
            assert!(actor.is_alive(), "{name}");
            assert_eq!(relay_routes(&mesh, actor), 1, "{name}");
            assert_eq!(session_stream_receiver_count(&mesh, name).await, 1);
            release_session_stream_receivers(&mesh, name).await;
        }
    }

    /// A backend whose contract handshake builds its provider slowly, standing in
    /// for a peer that must load a model before it can answer.
    struct SlowContractBackend {
        delay: Duration,
        seen: Arc<parking_lot::Mutex<usize>>,
    }

    #[async_trait]
    impl crate::RemoteProviderBackend for SlowContractBackend {
        type Error = crate::RemoteProviderHostError;

        async fn build_provider(
            &self,
            _request: crate::ProviderBuildRequest,
        ) -> Result<Arc<dyn LLMProvider>, Self::Error> {
            *self.seen.lock() += 1;
            tokio::time::sleep(self.delay).await;
            Ok(Arc::new(RecordingProvider {
                seen: Arc::new(parking_lot::Mutex::new(Vec::new())),
            }))
        }
    }
}
