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
use crate::peer_access::SharingProtocol;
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

type PeerNodeResolver = Arc<
    dyn Fn(&MeshHandle, &str) -> Pin<Box<dyn Future<Output = Option<NodeId>> + Send>> + Send + Sync,
>;

#[derive(Clone)]
pub(crate) struct MeshPolicy {
    pub(crate) router: Arc<InboundRouter>,
    pub(crate) store: Arc<dyn QuotaStore>,
}

#[derive(Clone)]
pub struct MeshHandle {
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
    config_scopes: Arc<RwLock<Vec<MeshScopeId>>>,
    pub(crate) catalog_refresh_generation: Arc<std::sync::atomic::AtomicU64>,
    peer_node_resolver: Option<PeerNodeResolver>,
    pub(crate) iroh_diagnostics: crate::iroh_diagnostics::IrohDiagnostics,
    known_sharing: Arc<RwLock<std::collections::HashSet<PeerId>>>,
    pub(crate) policy: Option<MeshPolicy>,
    pub(crate) sharing_enabled: bool,
}

impl std::fmt::Debug for MeshHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeshHandle")
            .field("peer_id", &self.peer_id)
            .field("local_hostname", &self.local_hostname)
            .field("re_register_fns_count", &self.re_register_fns.read().len())
            .field("has_invite_store", &self.invite_store.is_some())
            .field("has_mesh_state_store", &self.mesh_state_store.is_some())
            .field("transport_mode", &self.transport_mode)
            .finish_non_exhaustive()
    }
}

impl MeshHandle {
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
            config_scopes: Arc::new(RwLock::new(Vec::new())),
            catalog_refresh_generation: Default::default(),
            peer_node_resolver: None,
            iroh_diagnostics: Default::default(),
            known_sharing: Default::default(),
            policy: None,
            sharing_enabled: false,
        }
    }

    pub fn with_peer_node_resolver(mut self, resolver: PeerNodeResolver) -> Self {
        self.peer_node_resolver = Some(resolver);
        self
    }

    /// Relay health is independent of peer liveness and mesh authorization.
    pub fn iroh_diagnostics(&self) -> Option<crate::IrohTransportDiagnostics> {
        self.iroh_diagnostics.snapshot()
    }

    pub fn peer_id(&self) -> &PeerId {
        &self.peer_id
    }

    /// The guarded route registry for local resource exports.
    pub fn inbound_router(&self) -> Option<&Arc<InboundRouter>> {
        self.policy.as_ref().map(|policy| &policy.router)
    }

    /// The host's policy store, when this mesh was bootstrapped with one.
    pub fn quota_store(&self) -> Option<&Arc<dyn QuotaStore>> {
        self.policy.as_ref().map(|policy| &policy.store)
    }

    /// An outbound handle that can be retained by a registered ingress handler
    /// without keeping the ingress router alive through a reference cycle.
    pub fn sharing_egress(&self) -> Self {
        let mut egress = self.clone();
        egress.policy = None;
        egress
    }

    /// Probe the remote transport without performing a protected operation.
    /// Once a peer has negotiated v1 it cannot silently downgrade in this runtime.
    pub async fn sharing_protocol(
        &self,
        peer: PeerId,
    ) -> Result<SharingProtocol, SharingCallError> {
        match self.sharing_exchange(peer, SharingRequest::Probe).await {
            Ok(SharingResponse::Supported) => {
                self.known_sharing.write().insert(peer);
                Ok(SharingProtocol::V1)
            }
            Ok(_) => Err(SharingCallError::UnexpectedReply),
            Err(SharingCallError::UnsupportedProtocol)
                if !self.known_sharing.read().contains(&peer) =>
            {
                Ok(SharingProtocol::Legacy)
            }
            Err(error) => Err(error),
        }
    }

    /// Whether this runtime negotiates the sharing protocol with its peers
    /// (a mesh started with access policy). Without it every request uses the
    /// legacy wire format.
    pub fn sharing_enabled(&self) -> bool {
        self.sharing_enabled
    }

    /// Select the protocol on a guarded mesh. An older local runtime has only
    /// the legacy transport; it cannot negotiate v1.
    pub async fn select_sharing_protocol(
        &self,
        peer: PeerId,
        timeout: Duration,
    ) -> Result<SharingProtocol, SharingCallError> {
        if !self.sharing_enabled {
            return Ok(SharingProtocol::Legacy);
        }
        if self.known_sharing.read().contains(&peer) {
            return Ok(SharingProtocol::V1);
        }
        tokio::time::timeout(timeout, self.sharing_protocol(peer))
            .await
            .map_err(|_| {
                SharingCallError::Transport(libp2p::request_response::OutboundFailure::Timeout)
            })?
    }

    /// Send a grant-aware operation. Errors never fall back to the legacy route.
    pub async fn sharing_call(
        &self,
        peer: PeerId,
        request: SwarmRequest,
    ) -> Result<SwarmResponse, SharingCallError> {
        match self
            .sharing_exchange(peer, SharingRequest::Actor(Box::new(request)))
            .await?
        {
            SharingResponse::Actor(result) => {
                self.known_sharing.write().insert(peer);
                result.map_err(SharingCallError::from)
            }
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

    /// Whether these handles use the same local registration owner.
    pub fn same_export_runtime(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.registration_states, &other.registration_states)
            && match (self.inbound_router(), other.inbound_router()) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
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

    pub fn set_config_scopes(&mut self, scopes: Vec<MeshScopeId>) {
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

    pub fn leave_iroh_scope(&self, mesh_id: &str) -> Result<bool, InviteError> {
        let Some(store) = &self.mesh_state_store else {
            return Ok(false);
        };
        let removed = store.write().mark_left(mesh_id)?;
        if !removed {
            return Ok(false);
        }

        let scope = MeshScopeId::Iroh {
            mesh_id: mesh_id.to_string(),
        };
        let prefix = scope.dht_prefix();
        self.re_register_fns
            .write()
            .retain(|name, _| !name.starts_with(&prefix));
        self.config_scopes
            .write()
            .retain(|existing| existing != &scope);

        let _ = self.peer_events_tx.send(MeshEvent::ScopeLeft(scope));
        let _ = self.swarm_cmd_tx.send(SwarmCommand::LeaveIrohScope {
            mesh_id: mesh_id.to_string(),
        });
        Ok(true)
    }

    pub fn best_route_for_peer(&self, peer_id: &PeerId) -> Option<MeshRoute> {
        self.routes.best_route_for_peer(peer_id)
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

    fn test_mesh_with_stores(
        mode: MeshTransportMode,
    ) -> (
        tempfile::TempDir,
        MeshHandle,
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

        let mesh = MeshHandle::new(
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

    #[tokio::test]
    async fn failure_does_not_trigger_a_legacy_downgrade() {
        let (_dir, mut mesh, _events, mut commands) = test_mesh_with_stores(MeshTransportMode::Lan);
        mesh.sharing_enabled = true;
        let peer = PeerId::random();
        let exchange = tokio::spawn(async move {
            for result in [
                Err(SharingCallError::Transport(
                    libp2p::request_response::OutboundFailure::Timeout,
                )),
                Ok(SharingResponse::Supported),
                Err(SharingCallError::UnsupportedProtocol),
            ] {
                let Some(SwarmCommand::Sharing {
                    peer: target,
                    request: SharingRequest::Probe,
                    tx,
                }) = commands.recv().await
                else {
                    panic!("expected a mesh capability probe");
                };
                assert_eq!(target, peer);
                tx.send(result).unwrap();
            }
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            let failed: Result<(), _> = crate::request_timeout::with_sharing_protocol(
                &mesh,
                Some(peer),
                Duration::from_secs(1),
                async { panic!("a failed probe must not run the guarded operation") },
                async { panic!("a failed probe must not run the legacy operation") },
            )
            .await;
            assert!(matches!(
                failed,
                Err(SharingCallError::Transport(
                    libp2p::request_response::OutboundFailure::Timeout
                ))
            ));
            assert_eq!(
                mesh.sharing_protocol(peer).await.unwrap(),
                SharingProtocol::V1
            );
            assert!(matches!(
                mesh.sharing_protocol(peer).await,
                Err(SharingCallError::UnsupportedProtocol)
            ));
            exchange.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn guarded_rejection_is_not_replayed_and_legacy_uses_only_legacy() {
        use crate::mesh_ingress::SharingRejection;
        use crate::request_timeout::with_sharing_protocol;
        use kameo::actor::ActorId;

        let (_dir, mut mesh, _, mut commands) = test_mesh_with_stores(MeshTransportMode::Lan);
        mesh.sharing_enabled = true;
        let guarded = PeerId::random();
        let legacy = PeerId::random();
        let actor_id = ActorId::new_with_peer_id(7, guarded);
        let timeout = Duration::from_secs(2);
        let exchange = tokio::spawn(async move {
            for (expected, response) in [
                (guarded, Ok(SharingResponse::Supported)),
                (legacy, Err(SharingCallError::UnsupportedProtocol)),
            ] {
                let Some(SwarmCommand::Sharing {
                    peer,
                    request: SharingRequest::Probe,
                    tx,
                }) = commands.recv().await
                else {
                    panic!("expected a probe to {expected}");
                };
                assert_eq!(peer, expected);
                tx.send(response).unwrap();
                if expected == guarded {
                    let Some(SwarmCommand::Sharing {
                        peer,
                        request: SharingRequest::Actor(request),
                        tx,
                    }) = commands.recv().await
                    else {
                        panic!("expected the v1 actor call");
                    };
                    assert_eq!(peer, guarded);
                    assert!(
                        matches!(*request, SwarmRequest::Ask { actor_id: id, .. } if id == actor_id)
                    );
                    tx.send(Ok(SharingResponse::Actor(Err(SharingRejection::Denied))))
                        .unwrap();
                }
            }
        });
        let result = with_sharing_protocol(
            &mesh,
            Some(guarded),
            timeout,
            mesh.sharing_call(
                guarded,
                SwarmRequest::Ask {
                    actor_id,
                    actor_remote_id: "fixture.actor".into(),
                    message_remote_id: "fixture.request".into(),
                    payload: vec![],
                    mailbox_timeout: Some(timeout),
                    reply_timeout: Some(timeout),
                    immediate: false,
                },
            ),
            async { panic!("must not replay a rejected call as legacy") },
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            Err(SharingCallError::Rejected(SharingRejection::Denied))
        ));
        let result = with_sharing_protocol(
            &mesh,
            Some(legacy),
            timeout,
            async { panic!("a legacy peer must not receive a v1 actor request") },
            async { "legacy" },
        )
        .await
        .unwrap();
        assert_eq!(result, "legacy");
        tokio::time::timeout(timeout, exchange)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn guarded_ask_preserves_typed_replies_and_uses_the_selected_peer() {
        use crate::mesh_state::MeshAccessStore;
        use crate::request_timeout::{SharingAskError, ask_sharing_v1};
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
            let ask = || ask_sharing_v1::<_, _, u32, String>(&mesh, &remote, &msg, timeout);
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
            SwarmCommand::LeaveIrohScope { mesh_id: left } if left == mesh_id
        ));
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
        let (_dir, mut mesh, _events_rx, _swarm_cmd_rx) =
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
