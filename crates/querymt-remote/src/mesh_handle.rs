use kameo::remote;
use kameo::remote::messaging::{SwarmRequest, SwarmResponse};
use libp2p::PeerId;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};

use crate::mesh_events::MeshEvent;
use crate::mesh_ingress::{InboundRouter, SharingCallError, SharingRequest, SharingResponse};
use crate::mesh_routes::{MeshRoute, RouteTable};
use crate::mesh_runtime_support::{DialReason, SwarmCommand};
use crate::peer_access::quota::QuotaStore;
use crate::{
    InviteError, InviteGrant, InvitePermissions, InviteStore, MeshScopeId, MeshStateStore,
    MeshTransportMode, NodeId, PeerEntry, SignedInviteGrant, mesh_id_for,
};

pub type ReRegisterFn = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

#[derive(Default)]
struct RegistrationState {
    generation: AtomicU64,
    operation: tokio::sync::Mutex<()>,
    last_warning: parking_lot::Mutex<Option<std::time::Instant>>,
}

async fn withdraw_registration(name: &str) {
    if let Err(error) = remote::unregister(name.to_owned()).await {
        log::debug!("MeshHandle: failed to withdraw '{name}' from DHT: {error}");
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RemoteLookupError {
    #[error("remote actor lookup timed out after {timeout:?}")]
    Timeout { timeout: Duration },
    #[error(transparent)]
    Registry(#[from] kameo::error::RegistryError),
}

/// What tearing down an iroh mesh scope came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeTeardown {
    /// There was nothing to tear down: no membership (or unsaved scope).
    NotHeld,
    /// The swarm confirmed it dropped the mesh's routes and connections.
    Applied,
    /// The membership change was made, but the swarm did not confirm the
    /// teardown in time (or went away): routes may still be in place.
    Unconfirmed,
}

/// How long a leave waits for the swarm to apply it.
const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// The sharing-wire budget of a node whose runtime did not configure one: the
/// default of `request_timeout_secs`.
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

/// A teardown handed to the swarm: the membership change is already made,
/// only the swarm's acknowledgement is left to wait for. Dropping it stops
/// waiting and changes nothing.
#[derive(Debug)]
pub struct PendingTeardown {
    mesh_id: String,
    applied: tokio::sync::oneshot::Receiver<()>,
}

impl PendingTeardown {
    /// Wait (bounded) for the swarm to acknowledge the teardown.
    pub async fn wait(self) -> ScopeTeardown {
        await_teardown(&self.mesh_id, self.applied).await
    }
}

/// Wait (bounded) for the swarm to acknowledge the teardown of `mesh_id`.
async fn await_teardown(
    mesh_id: &str,
    applied: tokio::sync::oneshot::Receiver<()>,
) -> ScopeTeardown {
    match tokio::time::timeout(TEARDOWN_TIMEOUT, applied).await {
        Ok(Ok(())) => ScopeTeardown::Applied,
        Ok(Err(_)) => {
            log::warn!("MeshHandle: the swarm dropped the teardown of mesh {mesh_id} unconfirmed");
            ScopeTeardown::Unconfirmed
        }
        Err(_) => {
            log::warn!(
                "MeshHandle: the teardown of mesh {mesh_id} was not applied within {TEARDOWN_TIMEOUT:?}"
            );
            ScopeTeardown::Unconfirmed
        }
    }
}

type PeerNodeResolver = Arc<
    dyn Fn(&MeshEgress, &str) -> Pin<Box<dyn Future<Output = Option<NodeId>> + Send>> + Send + Sync,
>;

#[derive(Clone)]
pub(crate) struct MeshPolicy {
    pub(crate) router: Arc<InboundRouter>,
    pub(crate) store: Arc<dyn QuotaStore>,
}

/// Everything a mesh node does that does not need its access policy: outbound
/// asks, actor registration and lookup, peer identity, routes, scopes and peer
/// events. A handler registered on the [`InboundRouter`] holds this type, so it
/// does not keep the router alive through a reference cycle.
#[derive(Clone)]
pub struct MeshEgress {
    peer_id: PeerId,
    pub(crate) peer_events_tx: broadcast::Sender<MeshEvent>,
    routes: Arc<RouteTable>,
    local_hostname: Arc<String>,
    pub(crate) re_register_fns: Arc<RwLock<HashMap<String, ReRegisterFn>>>,
    registration_states: Arc<parking_lot::Mutex<HashMap<String, Weak<RegistrationState>>>>,
    keypair: Arc<libp2p::identity::Keypair>,
    invite_store: Option<Arc<RwLock<InviteStore>>>,
    mesh_state_store: Option<Arc<RwLock<MeshStateStore>>>,
    transport_mode: MeshTransportMode,
    swarm_cmd_tx: mpsc::UnboundedSender<SwarmCommand>,
    shutdown_lock: Arc<tokio::sync::Mutex<()>>,
    stream_reconnect_grace: std::time::Duration,
    /// The exchange budget of the node's sharing wire: no reply to a request can
    /// take longer, whatever a caller asks for (see `MeshEgress::request_timeout`).
    request_timeout: std::time::Duration,
    config_scopes: Arc<RwLock<Vec<MeshScopeId>>>,
    pub(crate) catalog_refresh_generation: Arc<std::sync::atomic::AtomicU64>,
    peer_node_resolver: Option<PeerNodeResolver>,
    pub(crate) iroh_diagnostics: crate::iroh_diagnostics::IrohDiagnostics,
    /// The node's own router, for requests the node sends to itself (tests).
    #[cfg(any(test, feature = "test-support"))]
    loopback: Arc<std::sync::OnceLock<Weak<InboundRouter>>>,
}

/// A mesh node: its [`MeshEgress`] and the access policy that decides every
/// protected inbound request.
#[derive(Clone)]
pub struct MeshHandle {
    pub(crate) egress: MeshEgress,
    pub(crate) policy: MeshPolicy,
}

impl std::ops::Deref for MeshHandle {
    type Target = MeshEgress;

    fn deref(&self) -> &MeshEgress {
        &self.egress
    }
}

impl std::fmt::Debug for MeshHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.egress, f)
    }
}

impl MeshHandle {
    pub(crate) fn with_policy(egress: MeshEgress, policy: MeshPolicy) -> Self {
        #[cfg(any(test, feature = "test-support"))]
        let _ = egress.loopback.set(Arc::downgrade(&policy.router));
        Self { egress, policy }
    }

    /// A handle over an in-memory policy, for tests that need no real store.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_for_test(
        peer_id: PeerId,
        peer_events_tx: broadcast::Sender<MeshEvent>,
        routes: Arc<RouteTable>,
        local_hostname: String,
        re_register_fns: Arc<RwLock<HashMap<String, ReRegisterFn>>>,
        keypair: libp2p::identity::Keypair,
        invite_store: Option<Arc<RwLock<InviteStore>>>,
        mesh_state_store: Option<Arc<RwLock<MeshStateStore>>>,
        transport_mode: MeshTransportMode,
        swarm_cmd_tx: mpsc::UnboundedSender<SwarmCommand>,
        stream_reconnect_grace: std::time::Duration,
    ) -> Self {
        let store: Arc<dyn QuotaStore> =
            Arc::new(crate::MeshAccessStore::new(MeshStateStore::in_memory()));
        let router = Arc::new(InboundRouter::new(peer_id, store.clone()));
        Self::with_policy(
            MeshEgress::new(
                peer_id,
                peer_events_tx,
                routes,
                local_hostname,
                re_register_fns,
                keypair,
                invite_store,
                mesh_state_store,
                transport_mode,
                swarm_cmd_tx,
                stream_reconnect_grace,
            ),
            MeshPolicy { router, store },
        )
    }

    /// A handle over an in-memory policy whose own identity is `peer` and that
    /// may send sharing requests to itself with Full access: the requests are
    /// delivered to its own router, as if a peer with this identity sent them.
    #[cfg(test)]
    pub(crate) async fn new_loopback_for_test(peer: PeerId) -> Self {
        let mesh = Self::new_for_test(
            peer,
            broadcast::channel(8).0,
            Arc::new(RouteTable::new(std::time::Duration::from_secs(60))),
            "loopback-fixture".into(),
            Default::default(),
            libp2p::identity::Keypair::generate_ed25519(),
            None,
            None,
            MeshTransportMode::Lan,
            mpsc::unbounded_channel().0,
            std::time::Duration::from_secs(5),
        );
        mesh.grant_full_to_self().await;
        mesh
    }

    /// Give this node Full access to itself (see [`Self::new_loopback_for_test`]).
    #[cfg(test)]
    pub(crate) async fn grant_full_to_self(&self) {
        let key = crate::peer_access::PeerGrantKey {
            host: crate::NodeId::from_peer_id(*self.peer_id()),
            peer: crate::NodeId::from_peer_id(*self.peer_id()),
        };
        let revision = self.policy.store.grant(&key).await.unwrap().revision;
        self.policy
            .store
            .replace_grant(&key, revision, crate::peer_access::PeerGrant::Full)
            .await
            .unwrap();
    }

    pub fn with_peer_node_resolver(mut self, resolver: PeerNodeResolver) -> Self {
        self.egress = self.egress.with_peer_node_resolver(resolver);
        self
    }

    /// A handle that reports `request_timeout` as its sharing-wire budget.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_request_timeout_for_test(mut self, request_timeout: std::time::Duration) -> Self {
        self.egress = self.egress.with_request_timeout(request_timeout);
        self
    }

    /// The guarded route registry for local resource exports.
    pub fn inbound_router(&self) -> &Arc<InboundRouter> {
        &self.policy.router
    }

    /// The host's policy store.
    pub fn quota_store(&self) -> &Arc<dyn QuotaStore> {
        &self.policy.store
    }

    /// An outbound handle that can be retained by a registered ingress handler
    /// without keeping the ingress router alive through a reference cycle.
    pub fn sharing_egress(&self) -> MeshEgress {
        self.egress.clone()
    }

    /// A handle on this node with an export runtime of its own: its routes
    /// and registrations are separate from this handle's, so a runtime that
    /// swaps one for the other withdraws what it exported through the first.
    /// For tests that replace a node's mesh in a process that can run only one
    /// swarm.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn with_separate_export_runtime(&self) -> Self {
        let mut egress = self.egress.clone();
        egress.registration_states = Default::default();
        egress.re_register_fns = Default::default();
        // Loopback requests go to the new router, not to this handle's.
        egress.loopback = Default::default();
        let store = self.policy.store.clone();
        let router = Arc::new(InboundRouter::new(*self.peer_id(), store.clone()));
        Self::with_policy(egress, MeshPolicy { router, store })
    }

    /// Whether these handles use the same local registration owner.
    pub fn same_export_runtime(&self, other: &Self) -> bool {
        Arc::ptr_eq(
            &self.egress.registration_states,
            &other.egress.registration_states,
        ) && Arc::ptr_eq(&self.policy.router, &other.policy.router)
    }
}

impl std::fmt::Debug for MeshEgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeshEgress")
            .field("peer_id", &self.peer_id)
            .field("local_hostname", &self.local_hostname)
            .field("re_register_fns_count", &self.re_register_fns.read().len())
            .field("has_invite_store", &self.invite_store.is_some())
            .field("has_mesh_state_store", &self.mesh_state_store.is_some())
            .field("transport_mode", &self.transport_mode)
            .finish_non_exhaustive()
    }
}

impl MeshEgress {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        peer_id: PeerId,
        peer_events_tx: broadcast::Sender<MeshEvent>,
        routes: Arc<RouteTable>,
        local_hostname: String,
        re_register_fns: Arc<RwLock<HashMap<String, ReRegisterFn>>>,
        keypair: libp2p::identity::Keypair,
        invite_store: Option<Arc<RwLock<InviteStore>>>,
        mesh_state_store: Option<Arc<RwLock<MeshStateStore>>>,
        transport_mode: MeshTransportMode,
        swarm_cmd_tx: mpsc::UnboundedSender<SwarmCommand>,
        stream_reconnect_grace: std::time::Duration,
    ) -> Self {
        Self {
            peer_id,
            peer_events_tx,
            routes,
            local_hostname: Arc::new(local_hostname),
            re_register_fns,
            registration_states: Default::default(),
            keypair: Arc::new(keypair),
            invite_store,
            mesh_state_store,
            transport_mode,
            swarm_cmd_tx,
            shutdown_lock: Arc::new(tokio::sync::Mutex::new(())),
            stream_reconnect_grace,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            config_scopes: Arc::new(RwLock::new(Vec::new())),
            catalog_refresh_generation: Default::default(),
            peer_node_resolver: None,
            iroh_diagnostics: Default::default(),
            #[cfg(any(test, feature = "test-support"))]
            loopback: Default::default(),
        }
    }

    pub fn with_peer_node_resolver(mut self, resolver: PeerNodeResolver) -> Self {
        self.peer_node_resolver = Some(resolver);
        self
    }

    /// Record the node's configured sharing-wire budget.
    pub(crate) fn with_request_timeout(mut self, request_timeout: std::time::Duration) -> Self {
        self.request_timeout = request_timeout;
        self
    }

    /// The longest a request to a peer can take to be answered.
    ///
    /// It is the node's `request_timeout`: the sharing wire gives up on a
    /// request after it, and a host bounds its own work by the smaller of its
    /// budget and the one the caller sends. A call that may have to load a model
    /// first asks for this much, because asking for more changes nothing.
    pub fn request_timeout(&self) -> std::time::Duration {
        self.request_timeout
    }

    /// Relay health is independent of peer liveness and mesh authorization.
    pub fn iroh_diagnostics(&self) -> Option<crate::IrohTransportDiagnostics> {
        self.iroh_diagnostics.snapshot()
    }

    pub fn peer_id(&self) -> &PeerId {
        &self.peer_id
    }

    /// Probe whether the peer speaks the sharing protocol, without performing a
    /// protected operation. `Ok(false)` means the peer's libp2p negotiation found
    /// no common protocol: its node runs an incompatible build.
    pub async fn sharing_protocol(&self, peer: PeerId) -> Result<bool, SharingCallError> {
        match self.sharing_exchange(peer, SharingRequest::Probe).await {
            Ok(SharingResponse::Supported) => Ok(true),
            Ok(_) => Err(SharingCallError::UnexpectedReply),
            Err(SharingCallError::UnsupportedProtocol) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Send a grant-aware operation.
    pub async fn sharing_call(
        &self,
        peer: PeerId,
        request: SwarmRequest,
    ) -> Result<SwarmResponse, SharingCallError> {
        match self
            .sharing_exchange(peer, SharingRequest::Actor(Box::new(request)))
            .await?
        {
            SharingResponse::Actor(result) => result.map_err(SharingCallError::from),
            SharingResponse::Supported | SharingResponse::Trust(_) | SharingResponse::TrustBusy => {
                Err(SharingCallError::UnexpectedReply)
            }
        }
    }

    async fn sharing_exchange(
        &self,
        peer: PeerId,
        request: SharingRequest,
    ) -> Result<SharingResponse, SharingCallError> {
        // A node cannot dial itself. Tests that simulate several nodes in one
        // process deliver a request to the node's own router, as the protocol
        // would deliver it from a peer with this node's identity.
        #[cfg(any(test, feature = "test-support"))]
        if peer == self.peer_id
            && let Some(router) = self.loopback.get().and_then(Weak::upgrade)
        {
            return match request {
                SharingRequest::Probe => Ok(SharingResponse::Supported),
                SharingRequest::Actor(request) => {
                    use crate::mesh_ingress::MeshIngress;
                    Ok(SharingResponse::Actor(
                        router.handle_v1(peer, *request).await,
                    ))
                }
                SharingRequest::Trust(_) => Err(SharingCallError::Unavailable),
            };
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.swarm_cmd_tx
            .send(SwarmCommand::Sharing { peer, request, tx })
            .map_err(|_| SharingCallError::Unavailable)?;
        // The swarm drops a pending reply when it stops, possibly after the
        // request was sent: report it as in flight, not as never delivered.
        rx.await.map_err(|_| {
            SharingCallError::Transport(libp2p::request_response::OutboundFailure::ConnectionClosed)
        })?
    }

    pub fn local_hostname(&self) -> &str {
        &self.local_hostname
    }

    pub fn is_peer_alive(&self, peer_id: &PeerId) -> bool {
        self.routes.is_peer_alive(peer_id)
    }

    pub fn stream_reconnect_grace(&self) -> std::time::Duration {
        self.stream_reconnect_grace
    }

    #[cfg(any(test, feature = "kameo-mesh"))]
    pub fn inject_known_peer_for_test(&self, peer_id: PeerId) {
        self.routes.upsert_addrs(
            peer_id,
            crate::MeshTransportKind::Lan,
            MeshScopeId::lan_default(),
            [libp2p::Multiaddr::empty()],
            100,
        );
    }

    /// Give `peer_id` a route in the iroh mesh `mesh_id`, as a connection
    /// admitted to it would.
    #[cfg(any(test, feature = "kameo-mesh"))]
    pub fn inject_iroh_route_for_test(&self, peer_id: PeerId, mesh_id: &str) {
        self.routes.upsert_addrs(
            peer_id,
            crate::MeshTransportKind::Iroh,
            MeshScopeId::Iroh {
                mesh_id: mesh_id.to_string(),
            },
            [libp2p::Multiaddr::empty()],
            70,
        );
    }

    /// Drop every route to `peer_id`, as an expired connection does.
    #[cfg(any(test, feature = "kameo-mesh"))]
    pub fn drop_routes_for_test(&self, peer_id: &PeerId) {
        self.routes.remove_peer(peer_id);
    }

    pub fn subscribe_peer_events(&self) -> broadcast::Receiver<MeshEvent> {
        self.peer_events_tx.subscribe()
    }

    pub async fn register_actor<A>(
        &self,
        actor_ref: kameo::actor::ActorRef<A>,
        name: impl Into<String>,
    ) where
        A: kameo::Actor + kameo::remote::RemoteActor,
    {
        let _ = self.start_register_actor(actor_ref, name).await;
    }

    /// Install the registration before returning, then publish in the background.
    /// Owners can serialize this call with deregistration without awaiting DHT I/O.
    pub fn start_register_actor<A>(
        &self,
        actor_ref: kameo::actor::ActorRef<A>,
        name: impl Into<String>,
    ) -> tokio::task::JoinHandle<()>
    where
        A: kameo::Actor + kameo::remote::RemoteActor,
    {
        let name = name.into();
        let re_register = {
            let mut states = self.registration_states.lock();
            states.retain(|_, state| state.strong_count() > 0);
            let state = states
                .get(&name)
                .and_then(Weak::upgrade)
                .unwrap_or_default();
            states.insert(name.clone(), Arc::downgrade(&state));
            let mut callbacks = self.re_register_fns.write();
            let generation = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
            let weak_actor = actor_ref.downgrade();
            let weak_callbacks = Arc::downgrade(&self.re_register_fns);
            let callback_name = name.clone();
            let register: ReRegisterFn = Arc::new(move || {
                let state = state.clone();
                let weak_actor = weak_actor.clone();
                let callbacks = weak_callbacks.clone();
                let name = callback_name.clone();
                Box::pin(async move {
                    // A replacement and withdrawal share this gate, including
                    // operations that were already in flight when superseded.
                    let _operation = state.operation.lock().await;
                    if state.generation.load(Ordering::SeqCst) != generation {
                        return;
                    }
                    let Some(actor) = weak_actor.upgrade().filter(|actor| actor.is_alive()) else {
                        if let Some(callbacks) = callbacks.upgrade() {
                            let mut callbacks = callbacks.write();
                            if state.generation.load(Ordering::SeqCst) == generation {
                                callbacks.remove(&name);
                            }
                        }
                        withdraw_registration(&name).await;
                        return;
                    };
                    actor.into_remote_ref().await;
                    if let Err(error) = actor.register(name.clone()).await {
                        let mut last = state.last_warning.lock();
                        if last.is_none_or(|last| last.elapsed() >= Duration::from_secs(60)) {
                            log::warn!("MeshHandle: failed to register '{name}' in DHT: {error}");
                            *last = Some(std::time::Instant::now());
                        } else {
                            log::debug!("MeshHandle: failed to register '{name}' in DHT: {error}");
                        }
                    }
                    if state.generation.load(Ordering::SeqCst) != generation || !actor.is_alive() {
                        withdraw_registration(&name).await;
                    }
                })
            });
            callbacks.insert(name, register.clone());
            register
        };
        // Keep the actor alive for initial publication, without making the
        // long-lived re-registration callback own it.
        tokio::spawn(async move {
            let _keep_alive = actor_ref;
            re_register().await;
        })
    }

    pub async fn lookup_actor<A>(
        &self,
        name: impl Into<String>,
    ) -> Result<Option<kameo::actor::RemoteActorRef<A>>, kameo::error::RegistryError>
    where
        A: kameo::Actor + kameo::remote::RemoteActor,
    {
        const BACKOFF_MS: &[u64] = &[250, 500, 1_000];
        let name: String = name.into();

        if let Some(r) = kameo::actor::RemoteActorRef::<A>::lookup(name.clone()).await? {
            return Ok(Some(r));
        }

        for &delay_ms in BACKOFF_MS {
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            if let Some(r) = kameo::actor::RemoteActorRef::<A>::lookup(name.clone()).await? {
                return Ok(Some(r));
            }
        }

        Ok(None)
    }

    pub async fn lookup_actor_no_retry<A>(
        &self,
        name: impl Into<String>,
    ) -> Result<Option<kameo::actor::RemoteActorRef<A>>, kameo::error::RegistryError>
    where
        A: kameo::Actor + kameo::remote::RemoteActor,
    {
        let name: String = name.into();
        kameo::actor::RemoteActorRef::<A>::lookup(name).await
    }

    pub async fn lookup_actor_with_timeout<A>(
        &self,
        name: impl Into<String>,
        timeout: Duration,
    ) -> Result<Option<kameo::actor::RemoteActorRef<A>>, RemoteLookupError>
    where
        A: kameo::Actor + kameo::remote::RemoteActor,
    {
        match tokio::time::timeout(timeout, self.lookup_actor::<A>(name)).await {
            Ok(result) => result.map_err(RemoteLookupError::from),
            Err(_) => Err(RemoteLookupError::Timeout { timeout }),
        }
    }

    pub async fn lookup_actor_no_retry_with_timeout<A>(
        &self,
        name: impl Into<String>,
        timeout: Duration,
    ) -> Result<Option<kameo::actor::RemoteActorRef<A>>, RemoteLookupError>
    where
        A: kameo::Actor + kameo::remote::RemoteActor,
    {
        match tokio::time::timeout(timeout, self.lookup_actor_no_retry::<A>(name)).await {
            Ok(result) => result.map_err(RemoteLookupError::from),
            Err(_) => Err(RemoteLookupError::Timeout { timeout }),
        }
    }

    pub fn lookup_all_actors<A>(&self, name: impl Into<String>) -> remote::LookupStream<A>
    where
        A: kameo::Actor + kameo::remote::RemoteActor,
    {
        kameo::actor::RemoteActorRef::<A>::lookup_all(name.into())
    }

    pub async fn resolve_peer_node_id(&self, peer_name: &str) -> Option<NodeId> {
        let resolver = self.peer_node_resolver.as_ref()?;
        resolver(self, peer_name).await
    }

    pub fn deregister_actor(&self, name: &str) {
        let states = self.registration_states.lock();
        let state = states.get(name).and_then(Weak::upgrade);
        let mut callbacks = self.re_register_fns.write();
        callbacks.remove(name);
        if let Some(state) = state {
            let generation = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
            let name = name.to_owned();
            tokio::spawn(async move {
                let _operation = state.operation.lock().await;
                if state.generation.load(Ordering::SeqCst) == generation {
                    withdraw_registration(&name).await;
                }
            });
        }
    }

    pub fn re_register_fns_count(&self) -> usize {
        self.re_register_fns.read().len()
    }

    pub fn has_re_register_fn(&self, name: &str) -> bool {
        self.re_register_fns.read().contains_key(name)
    }

    pub fn known_peer_ids(&self) -> Vec<PeerId> {
        self.routes.peer_ids()
    }

    pub fn set_config_scopes(&self, scopes: Vec<MeshScopeId>) {
        let mut guard = self.config_scopes.write();
        *guard = scopes;
        guard.sort_by_key(|s| s.to_string());
        guard.dedup();
    }

    pub fn ensure_scope(&self, scope: MeshScopeId) -> bool {
        let mut guard = self.config_scopes.write();
        if guard.contains(&scope) {
            return false;
        }
        guard.push(scope);
        guard.sort_by_key(|s| s.to_string());
        guard.dedup();
        true
    }

    pub fn join_iroh_scope(&self, mesh_id: &str, peers: Vec<PeerId>) {
        self.ensure_scope(MeshScopeId::Iroh {
            mesh_id: mesh_id.to_string(),
        });
        let _ = self.swarm_cmd_tx.send(SwarmCommand::JoinIrohScope {
            mesh_id: mesh_id.to_string(),
            peers,
        });
    }

    /// Hold the iroh mesh `mesh_id` again from its saved membership: its
    /// scope, with the saved peers as reconnect targets. Contacts nobody, so
    /// it never spends an invite. `false`, doing nothing, without an active
    /// saved membership.
    pub fn restore_iroh_scope(&self, mesh_id: &str) -> bool {
        let Some(store) = &self.mesh_state_store else {
            return false;
        };
        let peers = {
            let store = store.read();
            if store
                .get(mesh_id)
                .is_none_or(|entry| entry.status != crate::mesh_state::MeshStatus::Active)
            {
                return false;
            }
            store
                .reconnect_peers_for_mesh(mesh_id)
                .into_iter()
                .map(|peer| peer.peer_id)
                .chain(
                    store
                        .get(mesh_id)
                        .and_then(|entry| entry.membership_token.as_ref())
                        .map(|token| token.admitted_by.clone()),
                )
                .filter_map(|peer| peer.parse::<PeerId>().ok())
                .filter(|peer| peer != &self.peer_id)
                .collect::<std::collections::BTreeSet<_>>()
        };
        self.join_iroh_scope(mesh_id, peers.into_iter().collect());
        true
    }

    /// The peers routed in the iroh mesh `mesh_id` now, as saved peer entries.
    fn iroh_scope_route_peers(&self, mesh_id: &str) -> Vec<crate::invite::PeerEntry> {
        let scope = MeshScopeId::Iroh {
            mesh_id: mesh_id.to_string(),
        };
        self.routes
            .peer_ids()
            .into_iter()
            .filter(|peer| {
                self.routes.routes_for_peer(peer).iter().any(|route| {
                    route.transport == crate::MeshTransportKind::Iroh && route.scope == scope
                })
            })
            .map(|peer| crate::invite::PeerEntry {
                peer_id: peer.to_string(),
                addrs: vec![format!("/p2p/{peer}")],
            })
            .collect()
    }

    pub fn emit_scope_joined(&self, scope: MeshScopeId) {
        let _ = self.peer_events_tx.send(MeshEvent::ScopeJoined(scope));
    }

    pub fn active_scopes(&self) -> Vec<MeshScopeId> {
        let mut scopes = Vec::new();
        scopes.extend(self.config_scopes.read().iter().cloned());

        if let Some(store) = &self.mesh_state_store {
            for mesh_id in store.read().active_mesh_ids() {
                let scope = MeshScopeId::Iroh { mesh_id };
                if !scopes.contains(&scope) {
                    scopes.push(scope);
                }
            }
        }

        if self.transport_mode.has_lan() {
            let lan = MeshScopeId::lan_default();
            if !scopes.contains(&lan) {
                scopes.push(lan);
            }
        }

        scopes.sort_by_key(|s| s.to_string());
        scopes.dedup();
        scopes
    }

    pub fn joined_iroh_scopes(&self) -> Vec<MeshScopeId> {
        let Some(store) = &self.mesh_state_store else {
            return Vec::new();
        };
        store
            .read()
            .active_mesh_ids()
            .into_iter()
            .map(|mesh_id| MeshScopeId::Iroh { mesh_id })
            .collect()
    }

    pub fn request_shutdown(&self) {
        self.re_register_fns.write().clear();
        self.config_scopes.write().clear();
        let _ = self
            .swarm_cmd_tx
            .send(SwarmCommand::Shutdown { completion: None });
    }

    pub async fn shutdown(&self) {
        let _guard = self.shutdown_lock.lock().await;
        self.re_register_fns.write().clear();
        self.config_scopes.write().clear();
        let (completion, completed) = tokio::sync::oneshot::channel();
        if self
            .swarm_cmd_tx
            .send(SwarmCommand::Shutdown {
                completion: Some(completion),
            })
            .is_ok()
        {
            let _ = completed.await;
        }
    }

    /// Leave `mesh_id` without waiting for the swarm (see
    /// [`Self::begin_leave_iroh_scope`]).
    pub fn leave_iroh_scope(&self, mesh_id: &str) -> Result<bool, InviteError> {
        self.start_leave_iroh_scope(mesh_id, false, None)
    }

    /// Save `mesh_id` as left (with `forget_peers`, its members' sharing as
    /// still to forget, in the same write) and hand its teardown to the
    /// swarm: `None` when there was no membership to leave. Waiting on the
    /// returned [`PendingTeardown`] is optional.
    pub fn begin_leave_iroh_scope(
        &self,
        mesh_id: &str,
        forget_peers: bool,
    ) -> Result<Option<PendingTeardown>, InviteError> {
        let (completion, applied) = tokio::sync::oneshot::channel();
        if !self.start_leave_iroh_scope(mesh_id, forget_peers, Some(completion))? {
            return Ok(None);
        }
        Ok(Some(PendingTeardown {
            mesh_id: mesh_id.to_string(),
            applied,
        }))
    }

    fn start_leave_iroh_scope(
        &self,
        mesh_id: &str,
        forget_peers: bool,
        completion: Option<tokio::sync::oneshot::Sender<()>>,
    ) -> Result<bool, InviteError> {
        let Some(store) = &self.mesh_state_store else {
            return Ok(false);
        };
        let routed = self.iroh_scope_route_peers(mesh_id);
        let removed = store
            .write()
            .mark_left_forgetting(mesh_id, forget_peers, routed)?;
        if !removed {
            return Ok(false);
        }
        self.teardown_iroh_scope(mesh_id, completion);
        Ok(true)
    }

    /// Whether the runtime holds `mesh_id` (in memory, with its peers to
    /// reconnect) without an active saved membership: what a join leaves
    /// behind when the inviter refuses it before membership is saved.
    pub fn has_unsaved_iroh_scope(&self, mesh_id: &str) -> bool {
        let scope = MeshScopeId::Iroh {
            mesh_id: mesh_id.to_string(),
        };
        if !self.config_scopes.read().contains(&scope) {
            return false;
        }
        !self.mesh_state_store.as_ref().is_some_and(|store| {
            store
                .read()
                .get(mesh_id)
                .is_some_and(|entry| entry.status == crate::mesh_state::MeshStatus::Active)
        })
    }

    /// Undo the early [`Self::join_iroh_scope`] of a join that did not end in
    /// a saved membership: the same teardown as a leave, without a saved
    /// membership to mark. Never touches the saved state.
    pub fn abort_iroh_scope_join(&self, mesh_id: &str) {
        self.teardown_iroh_scope(mesh_id, None);
    }

    /// [`Self::abort_iroh_scope_join`] with a teardown that can be waited
    /// on: `None` when there was nothing to undo (no such scope, or the mesh
    /// has an active saved membership).
    pub fn begin_abort_iroh_scope_join(&self, mesh_id: &str) -> Option<PendingTeardown> {
        if !self.has_unsaved_iroh_scope(mesh_id) {
            return None;
        }
        let (completion, applied) = tokio::sync::oneshot::channel();
        self.teardown_iroh_scope(mesh_id, Some(completion));
        Some(PendingTeardown {
            mesh_id: mesh_id.to_string(),
            applied,
        })
    }

    /// Drop everything the runtime holds for the iroh mesh `mesh_id`: its
    /// published records, scope, routes and reconnect targets.
    fn teardown_iroh_scope(
        &self,
        mesh_id: &str,
        completion: Option<tokio::sync::oneshot::Sender<()>>,
    ) {
        let scope = MeshScopeId::Iroh {
            mesh_id: mesh_id.to_string(),
        };
        // Withdraw what this node published under the mesh, so its members
        // stop finding it there (a bare callback removal would leave the
        // records and any re-registration in flight).
        let prefix = scope.dht_prefix();
        let names: Vec<String> = self
            .re_register_fns
            .read()
            .keys()
            .filter(|name| name.starts_with(&prefix))
            .cloned()
            .collect();
        for name in names {
            self.deregister_actor(&name);
        }
        self.config_scopes
            .write()
            .retain(|existing| existing != &scope);

        let _ = self.peer_events_tx.send(MeshEvent::ScopeLeft(scope));
        let _ = self.swarm_cmd_tx.send(SwarmCommand::LeaveIrohScope {
            mesh_id: mesh_id.to_string(),
            completion,
        });
    }

    /// Whether `peer_id` is known only through meshes this node left.
    pub fn is_left_mesh_peer(&self, peer_id: &PeerId) -> bool {
        self.mesh_state_store
            .as_ref()
            .is_some_and(|store| store.read().is_left_mesh_peer(&peer_id.to_string()))
    }

    pub fn best_route_for_peer(&self, peer_id: &PeerId) -> Option<MeshRoute> {
        self.routes.best_route_for_peer(peer_id)
    }

    /// The scopes `peer_id` has a route in now (LAN, iroh meshes).
    pub fn peer_route_scopes(&self, peer_id: &PeerId) -> Vec<MeshScopeId> {
        self.routes
            .routes_for_peer(peer_id)
            .into_iter()
            .map(|route| route.scope)
            .collect()
    }

    pub fn route_peer_ids(&self) -> Vec<PeerId> {
        self.routes.peer_ids()
    }

    pub fn create_invite(
        &self,
        mesh_name: Option<String>,
        ttl_secs: Option<u64>,
        max_uses: Option<u32>,
        can_invite: bool,
    ) -> Result<SignedInviteGrant, InviteError> {
        let max_uses = max_uses.unwrap_or(1);
        let permissions = InvitePermissions {
            can_invite,
            role: "member".to_string(),
        };

        let mesh_name_for_scope = mesh_name.clone();
        let invite = if let Some(ref store) = self.invite_store {
            store.write().create_invite(
                &self.keypair,
                &self.peer_id.to_string(),
                mesh_name,
                ttl_secs,
                max_uses,
                permissions,
            )
        } else {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let expires_at = ttl_secs.map(|ttl| now + ttl).unwrap_or(0);

            let grant = InviteGrant {
                version: 3,
                invite_id: uuid::Uuid::now_v7().to_string(),
                inviter_peer_id: self.peer_id.to_string(),
                mesh_name,
                expires_at,
                max_uses,
                permissions,
            };
            grant.sign(&self.keypair)
        }?;

        let mesh_id = mesh_id_for(&self.peer_id.to_string(), mesh_name_for_scope.as_deref());
        self.ensure_scope(MeshScopeId::Iroh {
            mesh_id: mesh_id.clone(),
        });

        if let Some(ref store) = self.mesh_state_store {
            let _ = store.write().upsert_hosted_mesh(
                mesh_id,
                mesh_name_for_scope,
                Some(invite.grant.invite_id.clone()),
            );
        }

        Ok(invite)
    }

    pub fn keypair(&self) -> &libp2p::identity::Keypair {
        &self.keypair
    }

    pub fn invite_store(&self) -> Option<&Arc<RwLock<InviteStore>>> {
        self.invite_store.as_ref()
    }

    pub fn mesh_state_store(&self) -> Option<&Arc<RwLock<MeshStateStore>>> {
        self.mesh_state_store.as_ref()
    }

    pub fn update_mesh_state_peers(&self, mesh_id: &str, peers: Vec<PeerEntry>) {
        if let Some(ref store) = self.mesh_state_store {
            let _ = store.write().update_known_peers(mesh_id, peers);
        }
    }

    pub fn transport_mode(&self) -> MeshTransportMode {
        self.transport_mode.clone()
    }

    pub fn is_iroh_transport_internal(&self) -> bool {
        matches!(
            self.transport_mode,
            MeshTransportMode::Iroh | MeshTransportMode::Composite
        )
    }

    pub fn dial_peer(&self, peer_id: &PeerId) {
        self.dial_peer_with_scope(peer_id, None, DialReason::Manual);
    }

    pub fn dial_peer_for_admission(&self, peer_id: &PeerId, scope: MeshScopeId) {
        self.dial_peer_with_scope(peer_id, Some(scope), DialReason::Admission);
    }

    pub fn dial_existing_iroh_peer(&self, peer_id: &PeerId, scope: MeshScopeId) {
        self.dial_peer_with_scope(peer_id, Some(scope), DialReason::ExistingMeshPeer);
    }

    fn dial_peer_with_scope(
        &self,
        peer_id: &PeerId,
        scope: Option<MeshScopeId>,
        reason: DialReason,
    ) {
        if peer_id == &self.peer_id {
            return;
        }
        if matches!(self.transport_mode, MeshTransportMode::Lan) {
            return;
        }

        let _ = self.swarm_cmd_tx.send(SwarmCommand::DialPeer {
            peer_id: *peer_id,
            scope,
            reason,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh_events::MeshEvent;
    use parking_lot::RwLock;
    use std::collections::HashMap;

    async fn leave_applied(mesh: &MeshEgress, mesh_id: &str) -> ScopeTeardown {
        match mesh.begin_leave_iroh_scope(mesh_id, false).unwrap() {
            Some(pending) => pending.wait().await,
            None => ScopeTeardown::NotHeld,
        }
    }

    async fn abort_applied(mesh: &MeshEgress, mesh_id: &str) -> ScopeTeardown {
        match mesh.begin_abort_iroh_scope_join(mesh_id) {
            Some(pending) => pending.wait().await,
            None => ScopeTeardown::NotHeld,
        }
    }

    fn test_mesh_with_stores(
        mode: MeshTransportMode,
    ) -> (
        tempfile::TempDir,
        MeshEgress,
        broadcast::Receiver<MeshEvent>,
        mpsc::UnboundedReceiver<SwarmCommand>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mesh_state_path = dir.path().join("mesh_state.json");
        let invite_store_path = dir.path().join("invites.json");
        let mesh_state_store = Arc::new(RwLock::new(
            MeshStateStore::load_or_create(&mesh_state_path).unwrap(),
        ));
        let invite_store = Arc::new(RwLock::new(
            InviteStore::load_or_create(&invite_store_path).unwrap(),
        ));

        let keypair = libp2p::identity::Keypair::generate_ed25519();
        let peer_id = keypair.public().to_peer_id();
        let (peer_events_tx, peer_events_rx) = broadcast::channel(16);
        let routes = Arc::new(RouteTable::new(Duration::from_secs(90)));
        let re_register_fns = Arc::new(RwLock::new(HashMap::new()));
        let (swarm_cmd_tx, swarm_cmd_rx) = mpsc::unbounded_channel();

        let mesh = MeshEgress::new(
            peer_id,
            peer_events_tx,
            routes,
            "test-host".to_string(),
            re_register_fns,
            keypair,
            Some(invite_store),
            Some(mesh_state_store),
            mode,
            swarm_cmd_tx,
            Duration::from_secs(30),
        );

        (dir, mesh, peer_events_rx, swarm_cmd_rx)
    }

    #[derive(kameo::Actor)]
    struct CountingFixture;
    impl kameo::remote::RemoteActor for CountingFixture {
        const REMOTE_ID: &'static str = "test::counting_fixture";
    }
    impl kameo::remote::RemoteMessage<String> for CountingFixture {
        const REMOTE_ID: &'static str = "test::counting_fixture::ask";
    }

    /// A reference to an actor on `peer`, without any lookup.
    fn remote_fixture(peer: PeerId) -> kameo::actor::RemoteActorRef<CountingFixture> {
        rmp_serde::from_slice(
            &rmp_serde::to_vec(&(kameo::actor::ActorId::new_with_peer_id(7, peer),)).unwrap(),
        )
        .unwrap()
    }

    /// Answer every command with `reply` and count the outbound requests.
    fn answering_peer(
        mut commands: mpsc::UnboundedReceiver<SwarmCommand>,
        reply: fn() -> Result<SharingResponse, SharingCallError>,
    ) -> Arc<std::sync::atomic::AtomicUsize> {
        let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = sent.clone();
        tokio::spawn(async move {
            while let Some(SwarmCommand::Sharing { tx, .. }) = commands.recv().await {
                counter.fetch_add(1, Ordering::SeqCst);
                let _ = tx.send(reply());
            }
        });
        sent
    }

    #[tokio::test]
    async fn request_to_a_peer_without_the_sharing_protocol() {
        use crate::request_timeout::{RemoteAskFailure, SharingAskError, ask};
        use crate::{DeliveryCertainty, RemoteTransportFailureKind};

        crate::provider_host_actor::tests::init_local_actor_swarm();
        let (_dir, mesh, _events, commands) = test_mesh_with_stores(MeshTransportMode::Lan);
        let peer = PeerId::random();
        let sent = answering_peer(commands, || Err(SharingCallError::UnsupportedProtocol));
        let timeout = Duration::from_secs(2);
        let error = ask::<_, _, u32, String>(
            &mesh,
            &remote_fixture(peer),
            &"request".to_owned(),
            timeout,
            timeout,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error,
            SharingAskError::Sharing(SharingCallError::UnsupportedProtocol)
        ));
        // The report is a protocol mismatch the request never left for.
        let RemoteAskFailure::Transport(failure) = RemoteAskFailure::from(error) else {
            panic!("expected a transport failure");
        };
        assert_eq!(failure.kind, RemoteTransportFailureKind::ProtocolMismatch);
        assert_eq!(failure.delivery, DeliveryCertainty::NotDelivered);
        assert!(
            failure.to_string().contains("must run a compatible build"),
            "{failure}"
        );
        // No request in another format follows, then or later.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(sent.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn denied_request_is_not_repeated_in_another_format() {
        use crate::mesh_ingress::SharingRejection;
        use crate::request_timeout::{RemoteAskFailure, SharingAskError, ask};

        crate::provider_host_actor::tests::init_local_actor_swarm();
        let (_dir, mesh, _events, commands) = test_mesh_with_stores(MeshTransportMode::Lan);
        let peer = PeerId::random();
        let sent = answering_peer(commands, || {
            Ok(SharingResponse::Actor(Err(SharingRejection::Denied)))
        });
        let timeout = Duration::from_secs(2);
        let error = ask::<_, _, u32, String>(
            &mesh,
            &remote_fixture(peer),
            &"request".to_owned(),
            timeout,
            timeout,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error,
            SharingAskError::Sharing(SharingCallError::Rejected(SharingRejection::Denied))
        ));
        assert!(matches!(
            RemoteAskFailure::from(error),
            RemoteAskFailure::AccessDenied
        ));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(sent.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn sharing_probe_reports_support() {
        let (_dir, mesh, _events, mut commands) = test_mesh_with_stores(MeshTransportMode::Lan);
        let peer = PeerId::random();
        let exchange = tokio::spawn(async move {
            for result in [
                Ok(SharingResponse::Supported),
                Err(SharingCallError::UnsupportedProtocol),
                Err(SharingCallError::Transport(
                    libp2p::request_response::OutboundFailure::Timeout,
                )),
            ] {
                let Some(SwarmCommand::Sharing {
                    request: SharingRequest::Probe,
                    tx,
                    ..
                }) = commands.recv().await
                else {
                    panic!("expected a capability probe");
                };
                tx.send(result).unwrap();
            }
        });
        assert!(mesh.sharing_protocol(peer).await.unwrap());
        assert!(!mesh.sharing_protocol(peer).await.unwrap());
        assert!(matches!(
            mesh.sharing_protocol(peer).await,
            Err(SharingCallError::Transport(
                libp2p::request_response::OutboundFailure::Timeout
            ))
        ));
        exchange.await.unwrap();
    }

    #[tokio::test]
    async fn guarded_ask_preserves_typed_replies_and_uses_the_selected_peer() {
        use crate::mesh_state::MeshAccessStore;
        use crate::request_timeout::{SharingAskError, ask};
        use crate::{DirectoryMode, LanDiscovery, LanMeshConfig, MeshRuntimeConfig};
        use kameo::actor::{RemoteActorRef, Spawn};
        use kameo::error::RemoteSendError;
        use kameo::remote::{RemoteActor, RemoteMessage};

        #[derive(kameo::Actor)]
        struct ReplyFixture;
        impl RemoteActor for ReplyFixture {
            const REMOTE_ID: &'static str = "test::reply_fixture";
        }
        impl RemoteMessage<String> for ReplyFixture {
            const REMOTE_ID: &'static str = "test::reply_fixture::ask";
        }

        let (dir, mesh, _, mut commands) = test_mesh_with_stores(MeshTransportMode::Lan);
        let timeout = Duration::from_secs(5);
        let config = MeshRuntimeConfig {
            enabled: true,
            lan: Some(LanMeshConfig {
                listen: Some("/ip4/127.0.0.1/tcp/0".into()),
                discovery: LanDiscovery::None,
                directory: DirectoryMode::Kademlia,
            }),
            iroh_enabled: false,
            iroh_gso: false,
            iroh_dns: None,
            iroh_scopes: vec![],
            identity_file: Some(dir.path().join("identity")),
            request_timeout: timeout,
            stream_reconnect_grace: timeout,
            node_name: None,
            peers: vec![],
            auto_fallback: false,
            access: Default::default(),
        };
        let policy = Arc::new(MeshAccessStore::new(Arc::clone(
            mesh.mesh_state_store().unwrap(),
        )));
        let runtime = crate::bootstrap_mesh_runtime_with_policy(&config, policy)
            .await
            .unwrap();
        tokio::time::timeout(timeout, async {
            let actor = ReplyFixture::spawn(ReplyFixture);
            actor.register("reply-fixture").await.unwrap();
            let remote = RemoteActorRef::<ReplyFixture>::lookup("reply-fixture")
                .await
                .unwrap()
                .unwrap();
            let expected_id = actor.id();
            let expected_peer = *runtime.peer_id();
            let exchange = tokio::spawn(async move {
                for reply in [
                    Ok(rmp_serde::to_vec(&42_u32).unwrap()),
                    Err(RemoteSendError::HandlerError(rmp_serde::to_vec(&"rejected").unwrap())),
                    Err(RemoteSendError::HandlerError(rmp_serde::to_vec(&42_u32).unwrap())),
                    Ok(rmp_serde::to_vec(&"not a number").unwrap()),
                ] {
                    let Some(SwarmCommand::Sharing {
                        peer,
                        request: SharingRequest::Actor(request),
                        tx,
                    }) = commands.recv().await
                    else {
                        panic!("expected an ask over the guarded protocol");
                    };
                    let SwarmRequest::Ask { actor_id, payload, mailbox_timeout, reply_timeout, .. } = *request else {
                        panic!("expected an ask");
                    };
                    assert_eq!(peer, expected_peer);
                    assert_eq!(actor_id, expected_id);
                    assert_eq!(mailbox_timeout, Some(timeout));
                    assert_eq!(reply_timeout, Some(timeout));
                    assert_eq!(rmp_serde::from_slice::<String>(&payload).unwrap(), "request");
                    tx.send(Ok(SharingResponse::Actor(Ok(SwarmResponse::Ask(reply)))))
                        .unwrap();
                }
            });
            let msg = "request".to_owned();
            let ask = || ask::<_, _, u32, String>(&mesh, &remote, &msg, timeout, timeout);
            assert_eq!(ask().await.unwrap(), 42);
            assert!(matches!(ask().await, Err(SharingAskError::Actor(RemoteSendError::HandlerError(error))) if error == "rejected"));
            assert!(matches!(ask().await, Err(SharingAskError::Actor(RemoteSendError::DeserializeHandlerError(_)))));
            assert!(matches!(ask().await, Err(SharingAskError::Sharing(SharingCallError::UnexpectedReply))));
            exchange.await.unwrap();
            runtime.shutdown().await;
        })
        .await
        .unwrap();
    }

    #[test]
    fn leave_iroh_scope_removes_membership_emits_event_and_notifies_swarm() {
        let (_dir, mesh, mut events_rx, mut swarm_cmd_rx) =
            test_mesh_with_stores(MeshTransportMode::Composite);
        let mesh_id = "inviter:mesh-a";

        mesh.mesh_state_store()
            .unwrap()
            .write()
            .upsert_hosted_mesh(
                mesh_id.to_string(),
                Some("mesh-a".to_string()),
                Some("invite-a".to_string()),
            )
            .unwrap();
        mesh.ensure_scope(MeshScopeId::Iroh {
            mesh_id: mesh_id.to_string(),
        });
        mesh.re_register_fns.write().insert(
            format!(
                "scope::iroh::inviter%3Amesh-a::provider_host::peer::{}",
                mesh.peer_id()
            ),
            Arc::new(|| Box::pin(async {})),
        );

        let removed = mesh.leave_iroh_scope(mesh_id).unwrap();
        assert!(removed);
        assert!(mesh.joined_iroh_scopes().is_empty());
        assert_eq!(mesh.active_scopes(), vec![MeshScopeId::lan_default()]);
        assert!(mesh.re_register_fns.read().is_empty());

        assert!(matches!(
            events_rx.try_recv().unwrap(),
            MeshEvent::ScopeLeft(MeshScopeId::Iroh { mesh_id: left }) if left == mesh_id
        ));
        assert!(matches!(
            swarm_cmd_rx.try_recv().unwrap(),
            SwarmCommand::LeaveIrohScope { mesh_id: left, completion: None } if left == mesh_id
        ));
    }

    /// A mesh saved as joined but not held by the runtime is held again from
    /// its saved peers alone: the swarm gets the scope with the saved peers
    /// and the admitting peer as reconnect targets. A left mesh is not.
    #[test]
    fn a_saved_membership_is_restored_without_contacting_anyone() {
        let (_dir, mesh, _events_rx, mut swarm_cmd_rx) =
            test_mesh_with_stores(MeshTransportMode::Iroh);
        let inviter = PeerId::random();
        let member = PeerId::random();
        let mesh_id = format!("{inviter}:studio");
        let token = crate::invite::MembershipToken {
            version: 1,
            mesh_id: mesh_id.clone(),
            peer_id: mesh.peer_id().to_string(),
            admitted_by: inviter.to_string(),
            invite_id: "invite".into(),
            permissions: Default::default(),
            issued_at: 0,
            expires_at: 0,
            signature: String::new(),
        };
        let store = mesh.mesh_state_store().unwrap().clone();
        store
            .write()
            .upsert_joined_mesh(
                token,
                None,
                vec![crate::invite::PeerEntry {
                    peer_id: member.to_string(),
                    addrs: vec![format!("/p2p/{member}")],
                }],
            )
            .unwrap();
        let scope = MeshScopeId::Iroh {
            mesh_id: mesh_id.clone(),
        };
        assert!(!mesh.config_scopes.read().contains(&scope));

        assert!(mesh.restore_iroh_scope(&mesh_id));
        assert!(mesh.config_scopes.read().contains(&scope));
        let Ok(SwarmCommand::JoinIrohScope {
            mesh_id: joined,
            peers,
        }) = swarm_cmd_rx.try_recv()
        else {
            panic!("the swarm is told to hold the scope");
        };
        assert_eq!(joined, mesh_id);
        let peers: std::collections::BTreeSet<_> = peers.into_iter().collect();
        assert_eq!(peers, [inviter, member].into_iter().collect());

        assert!(store.write().mark_left(&mesh_id).unwrap());
        assert!(!mesh.restore_iroh_scope(&mesh_id), "a left mesh stays left");
        assert!(swarm_cmd_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_leave_the_swarm_never_confirms_is_reported_unconfirmed() {
        let (_dir, mesh, _events_rx, mut swarm_cmd_rx) =
            test_mesh_with_stores(MeshTransportMode::Composite);
        let mesh_id = "inviter:mesh-a";
        let token = crate::invite::MembershipToken {
            version: 1,
            mesh_id: mesh_id.to_string(),
            peer_id: mesh.peer_id().to_string(),
            admitted_by: "inviter".to_string(),
            invite_id: "invite-a".to_string(),
            permissions: Default::default(),
            issued_at: 0,
            expires_at: 0,
            signature: String::new(),
        };
        mesh.mesh_state_store()
            .unwrap()
            .write()
            .upsert_joined_mesh(token, None, vec![])
            .unwrap();

        // The swarm drops the completion instead of sending it.
        let swarm = tokio::spawn(async move {
            let Some(SwarmCommand::LeaveIrohScope { completion, .. }) = swarm_cmd_rx.recv().await
            else {
                panic!("expected a leave");
            };
            drop(completion);
        });
        assert_eq!(
            leave_applied(&mesh, mesh_id).await,
            ScopeTeardown::Unconfirmed
        );
        swarm.await.unwrap();
        assert!(
            !mesh
                .mesh_state_store()
                .unwrap()
                .read()
                .active_mesh_ids()
                .contains(&mesh_id.to_string()),
            "the saved leave stands"
        );
    }

    #[tokio::test]
    async fn leaving_withdraws_the_scope_registrations_and_waits_for_the_swarm() {
        let (_dir, mesh, _events_rx, mut swarm_cmd_rx) =
            test_mesh_with_stores(MeshTransportMode::Composite);
        let mesh_id = "inviter:mesh-a";
        let token = crate::invite::MembershipToken {
            version: 1,
            mesh_id: mesh_id.to_string(),
            peer_id: mesh.peer_id().to_string(),
            admitted_by: "inviter".to_string(),
            invite_id: "invite-a".to_string(),
            permissions: Default::default(),
            issued_at: 0,
            expires_at: 0,
            signature: String::new(),
        };
        mesh.mesh_state_store()
            .unwrap()
            .write()
            .upsert_joined_mesh(token, None, vec![])
            .unwrap();
        let scoped = format!(
            "scope::iroh::inviter%3Amesh-a::node_manager::peer::{}",
            mesh.peer_id()
        );
        let lan = format!(
            "scope::lan::default::node_manager::peer::{}",
            mesh.peer_id()
        );
        for name in [&scoped, &lan] {
            mesh.re_register_fns
                .write()
                .insert(name.clone(), Arc::new(|| Box::pin(async {})));
        }

        let swarm = tokio::spawn(async move {
            let Some(SwarmCommand::LeaveIrohScope {
                mesh_id,
                completion: Some(completion),
            }) = swarm_cmd_rx.recv().await
            else {
                panic!("expected a leave that waits for the swarm");
            };
            completion.send(()).unwrap();
            mesh_id
        });
        assert_eq!(leave_applied(&mesh, mesh_id).await, ScopeTeardown::Applied);
        assert_eq!(swarm.await.unwrap(), mesh_id);
        assert!(
            !mesh.has_re_register_fn(&scoped),
            "the left mesh's record is withdrawn"
        );
        assert!(mesh.has_re_register_fn(&lan), "other scopes keep theirs");
    }

    #[test]
    fn aborting_a_join_drops_the_unsaved_scope_without_touching_saved_state() {
        let (_dir, mesh, mut events_rx, mut swarm_cmd_rx) =
            test_mesh_with_stores(MeshTransportMode::Composite);
        let mesh_id = "inviter:mesh-a";
        let inviter = PeerId::random();
        // What a join does before the inviter answers.
        mesh.join_iroh_scope(mesh_id, vec![inviter]);
        assert!(matches!(
            swarm_cmd_rx.try_recv().unwrap(),
            SwarmCommand::JoinIrohScope { .. }
        ));
        assert!(mesh.has_unsaved_iroh_scope(mesh_id));
        assert!(mesh.joined_iroh_scopes().is_empty());

        mesh.abort_iroh_scope_join(mesh_id);

        assert!(!mesh.has_unsaved_iroh_scope(mesh_id));
        assert!(!mesh.active_scopes().contains(&MeshScopeId::Iroh {
            mesh_id: mesh_id.to_string()
        }));
        assert!(matches!(
            events_rx.try_recv().unwrap(),
            MeshEvent::ScopeLeft(MeshScopeId::Iroh { mesh_id: left }) if left == mesh_id
        ));
        assert!(matches!(
            swarm_cmd_rx.try_recv().unwrap(),
            SwarmCommand::LeaveIrohScope { mesh_id: left, completion: None } if left == mesh_id
        ));
        assert!(
            mesh.mesh_state_store()
                .unwrap()
                .read()
                .get(mesh_id)
                .is_none(),
            "an aborted join saves nothing"
        );
    }

    #[tokio::test]
    async fn a_saved_membership_is_not_an_unsaved_scope() {
        let (_dir, mesh, _events_rx, mut swarm_cmd_rx) =
            test_mesh_with_stores(MeshTransportMode::Composite);
        let mesh_id = "inviter:mesh-a";
        mesh.mesh_state_store()
            .unwrap()
            .write()
            .upsert_hosted_mesh(mesh_id.to_string(), Some("mesh-a".to_string()), None)
            .unwrap();
        mesh.ensure_scope(MeshScopeId::Iroh {
            mesh_id: mesh_id.to_string(),
        });

        assert!(!mesh.has_unsaved_iroh_scope(mesh_id));
        assert_eq!(abort_applied(&mesh, mesh_id).await, ScopeTeardown::NotHeld);
        assert!(swarm_cmd_rx.try_recv().is_err(), "nothing was torn down");
        assert_eq!(mesh.joined_iroh_scopes().len(), 1);
    }

    #[tokio::test]
    async fn dropping_an_unsaved_scope_waits_for_the_swarm() {
        let (_dir, mesh, _events_rx, mut swarm_cmd_rx) =
            test_mesh_with_stores(MeshTransportMode::Composite);
        let mesh_id = "inviter:mesh-a";
        mesh.join_iroh_scope(mesh_id, vec![PeerId::random()]);
        let _ = swarm_cmd_rx.try_recv();

        let swarm = tokio::spawn(async move {
            let Some(SwarmCommand::LeaveIrohScope {
                completion: Some(completion),
                ..
            }) = swarm_cmd_rx.recv().await
            else {
                panic!("expected a leave that waits for the swarm");
            };
            completion.send(()).unwrap();
        });
        assert_eq!(abort_applied(&mesh, mesh_id).await, ScopeTeardown::Applied);
        swarm.await.unwrap();
        assert!(!mesh.has_unsaved_iroh_scope(mesh_id));
    }

    #[test]
    fn leave_iroh_scope_missing_scope_returns_false_and_emits_nothing() {
        let (_dir, mesh, mut events_rx, mut swarm_cmd_rx) =
            test_mesh_with_stores(MeshTransportMode::Composite);
        mesh.mesh_state_store()
            .unwrap()
            .write()
            .upsert_hosted_mesh(
                "inviter:mesh-a".to_string(),
                Some("mesh-a".to_string()),
                Some("invite-a".to_string()),
            )
            .unwrap();

        let removed = mesh.leave_iroh_scope("inviter:mesh-b").unwrap();
        assert!(!removed);
        assert_eq!(
            mesh.joined_iroh_scopes(),
            vec![MeshScopeId::Iroh {
                mesh_id: "inviter:mesh-a".to_string()
            }]
        );
        assert!(matches!(
            events_rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        assert!(swarm_cmd_rx.try_recv().is_err());
    }

    #[test]
    fn create_invite_adds_iroh_scope_and_persists_hosted_mesh() {
        let (_dir, mesh, _events_rx, _swarm_cmd_rx) =
            test_mesh_with_stores(MeshTransportMode::Composite);
        mesh.set_config_scopes(vec![MeshScopeId::lan_default()]);

        let invite = mesh
            .create_invite(Some("mesh-a".to_string()), None, Some(1), false)
            .unwrap();
        let expected_mesh_id = mesh_id_for(&mesh.peer_id().to_string(), Some("mesh-a"));

        assert_eq!(invite.grant.mesh_name.as_deref(), Some("mesh-a"));
        assert!(mesh.active_scopes().contains(&MeshScopeId::Iroh {
            mesh_id: expected_mesh_id.clone()
        }));
        let stored = mesh
            .mesh_state_store()
            .unwrap()
            .read()
            .get(&expected_mesh_id)
            .unwrap()
            .clone();
        assert_eq!(stored.name.as_deref(), Some("mesh-a"));
        assert_eq!(stored.invite_ids, vec![invite.grant.invite_id]);
    }

    #[test]
    fn active_scopes_does_not_fallback_to_lan_for_iroh_only_mesh() {
        let (_dir, mesh, _events_rx, _swarm_cmd_rx) =
            test_mesh_with_stores(MeshTransportMode::Iroh);
        assert_eq!(mesh.active_scopes(), Vec::<MeshScopeId>::new());
    }

    #[tokio::test]
    async fn initial_publication_owns_the_last_actor_reference() {
        use crate::ProviderHostActor;
        use crate::provider_host_actor::tests::{RecordingBackend, init_local_actor_swarm};
        use kameo::actor::Spawn;

        init_local_actor_swarm();
        let (_dir, mesh, _, _) = test_mesh_with_stores(MeshTransportMode::Lan);
        let actor = ProviderHostActor::spawn(ProviderHostActor::new(Arc::new(RecordingBackend {
            seen: Default::default(),
        })));
        let id = actor.id();
        let weak = actor.downgrade();
        let publication = mesh.start_register_actor(actor, "owned-publication-fixture");
        assert!(
            weak.upgrade().is_some(),
            "publication dropped the last reference"
        );
        publication.await.unwrap();
        assert_eq!(
            mesh.lookup_actor_no_retry::<ProviderHostActor>("owned-publication-fixture")
                .await
                .unwrap()
                .unwrap()
                .id(),
            id,
        );
    }

    #[test]
    fn deregister_actor_removes_specific_re_register_fn() {
        let (_dir, mesh, _events_rx, _swarm_cmd_rx) =
            test_mesh_with_stores(MeshTransportMode::Composite);
        mesh.re_register_fns.write().insert(
            "scope::iroh::mesh-a::node_manager".to_string(),
            Arc::new(|| Box::pin(async {})),
        );
        mesh.re_register_fns.write().insert(
            "scope::iroh::mesh-b::node_manager".to_string(),
            Arc::new(|| Box::pin(async {})),
        );

        assert_eq!(mesh.re_register_fns_count(), 2);
        assert!(mesh.has_re_register_fn("scope::iroh::mesh-a::node_manager"));

        mesh.deregister_actor("scope::iroh::mesh-a::node_manager");

        assert_eq!(mesh.re_register_fns_count(), 1);
        assert!(!mesh.has_re_register_fn("scope::iroh::mesh-a::node_manager"));
        assert!(mesh.has_re_register_fn("scope::iroh::mesh-b::node_manager"));
    }
}
