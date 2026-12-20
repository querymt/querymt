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

fn provider_ask_error(error: SharingAskError<crate::RemoteProviderHostError>) -> LLMError {
    match error {
        SharingAskError::Sharing(error) => sharing_error(error),
        SharingAskError::Actor(error) => match provider_dispatch_error(error) {
            Ok(error) => error,
            Err(handler) => provider_handler_error(handler),
        },
    }
}

fn sharing_error(error: SharingCallError) -> LLMError {
    use querymt::error::{ProviderErrorKind, ProviderFailure, TransportErrorKind};
    // A failed dial sent nothing, so the request may be made again.
    if let SharingCallError::Transport(libp2p::request_response::OutboundFailure::DialFailure) =
        error
    {
        return LLMError::Transport {
            kind: TransportErrorKind::ConnectionRefused,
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
}

impl KameoMeshClientTransport {
    const STREAM_ROUTER_TIMEOUT: Duration = Duration::from_secs(10);
    const PROVIDER_CONTROL_TIMEOUT: Duration = Duration::from_secs(10);
    const PROVIDER_CHAT_REPLY_TIMEOUT: Duration = Duration::from_secs(600);

    pub fn new(mesh: MeshHandle) -> Self {
        Self { mesh }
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
        let timeout = Self::PROVIDER_CONTROL_TIMEOUT;
        ask(&self.mesh, host, message, timeout, timeout)
            .await
            .map_err(provider_ask_error)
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
        let timeout = Self::PROVIDER_CONTROL_TIMEOUT;
        ask(&self.mesh, host, &request, timeout, timeout)
            .await
            .map_err(provider_ask_error)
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
            .ok_or_else(|| sharing_error(SharingCallError::Unavailable))?;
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
        let control_timeout = Self::PROVIDER_CONTROL_TIMEOUT;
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
        .map_err(provider_ask_error)
    }

    async fn send_stream_request(
        &self,
        host: &Self::HostRef,
        request: GenericProviderStreamRequest<Self::RemoteRouterRef>,
    ) -> Result<(), LLMError> {
        let timeout = Self::PROVIDER_CONTROL_TIMEOUT;
        ask(&self.mesh, host, &request, timeout, timeout)
            .await
            .map_err(provider_ask_error)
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
        // A host built before reasoning effort `none` cannot decode it.
        let call = call.options(self.capabilities().options_for_peer(call.options));
        self.inner.chat(&call).await
    }

    async fn chat_stream(&self, call: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
        let call = call.options(self.capabilities().options_for_peer(call.options));
        self.inner.chat_stream(&call).await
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
    use crate::provider_host_actor::tests::{RecordingBackend, init_local_actor_swarm};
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
        let actor_error = |error| provider_ask_error(SharingAskError::Actor(error));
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
        assert!(
            sharing_error(SharingCallError::Transport(OutboundFailure::DialFailure)).is_retryable()
        );
        for failure in [OutboundFailure::Timeout, OutboundFailure::ConnectionClosed] {
            assert!(!sharing_error(SharingCallError::Transport(failure)).is_retryable());
        }
        assert!(!sharing_error(SharingCallError::Unavailable).is_retryable());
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
}
