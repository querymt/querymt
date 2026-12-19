//! `CachedMeshTransport` — a `DynMeshTransport` wrapper that maintains a
//! local peer→actor cache for near-instant lookups.
//!
//! ## How it works
//!
//! 1. **`register_actor`:** delegates to the inner `MeshHandle`.
//!
//! 2. **`lookup_actor` (via `DynMeshTransport` concrete methods):** checks the
//!    local `HashMap<String, CachedEntry>` first.  On hit, returns the cloned
//!    `RemoteActorRef` (zero network calls).  On miss, falls back to the inner
//!    `MeshHandle` (which already has Phase 1b retry built-in) and caches the
//!    result.
//!
//! 3. **On peer expiry (mDNS `Expired`):** evicts all cache entries for that
//!    peer (determined by `RemoteActorRef::id().peer_id()`).
//!
//! ## Cache representation
//!
//! Because `RemoteActorRef::new()` is `pub(crate)` in kameo we cannot
//! reconstruct refs from raw IDs. Instead we store the `RemoteActorRef`
//! itself (it implements `Clone`) boxed as `Arc<dyn Any + Send + Sync>` and
//! downcast on lookup. This is safe because each entry's actor type is fixed
//! at insertion time.
//!
//! ## Directory integration
//!
//! The runtime config can request cached actor lookup mode through
//! `querymt_remote::mesh_runtime_config::DirectoryMode::Cached`, which wraps the
//! underlying `MeshHandle` with `CachedMeshTransport` semantics.

use parking_lot::RwLock;
use std::any::Any;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use kameo::actor::{ActorRef, RemoteActorRef};
use libp2p::PeerId;
use tokio::sync::broadcast;

use super::mesh::{MeshHandle, PeerEvent};

// ── Cache entry ───────────────────────────────────────────────────────────────

struct CachedEntry {
    peer_id: Option<PeerId>,
    /// Type-erased `RemoteActorRef<A>` stored as `Any`. Downcast on lookup.
    ref_any: Arc<dyn Any + Send + Sync>,
    #[expect(dead_code, reason = "unused in some build configs")]
    cached_at: Instant,
}

// ── CachedMeshTransport ───────────────────────────────────────────────────────

/// A `DynMeshTransport` that maintains a local actor cache.
///
/// Constructed via [`CachedMeshTransport::new`] and converted into a
/// `DynMeshTransport`-compatible value by calling [`into_handle`].
pub struct CachedMeshTransport {
    inner: Arc<MeshHandle>,
    /// name → list of cached refs (one per peer that registered under that name)
    cache: Arc<RwLock<HashMap<String, Vec<CachedEntry>>>>,
}

impl CachedMeshTransport {
    /// Create a `CachedMeshTransport` wrapping `handle`.
    ///
    /// Starts a background task that evicts stale entries when a peer's mDNS
    /// record expires.
    pub async fn new(handle: MeshHandle) -> Self {
        let cache: Arc<RwLock<HashMap<String, Vec<CachedEntry>>>> =
            Arc::new(RwLock::new(HashMap::new()));

        let transport = Self {
            inner: Arc::new(handle),
            cache: Arc::clone(&cache),
        };

        // Start background task for cache maintenance.
        transport.spawn_cache_maintenance_task();

        transport
    }

    // ── Cache helpers ─────────────────────────────────────────────────────────

    /// Insert a typed `RemoteActorRef<A>` into the cache under `name`.
    fn insert<A: kameo::Actor + 'static + Send + Sync>(
        &self,
        name: &str,
        peer_id: Option<PeerId>,
        r: RemoteActorRef<A>,
    ) {
        let entry = CachedEntry {
            peer_id,
            ref_any: Arc::new(r) as Arc<dyn Any + Send + Sync>,
            cached_at: Instant::now(),
        };
        self.cache
            .write()
            .entry(name.to_string())
            .or_default()
            .push(entry);
    }

    /// Try to retrieve a typed `RemoteActorRef<A>` from the cache.
    ///
    /// `RemoteActorRef<A>` always implements `Clone` (independent of whether
    /// `A` is `Clone`), so no extra `Clone` bound on `A` is needed.
    fn get<A: kameo::Actor + 'static + Send + Sync>(
        &self,
        name: &str,
    ) -> Option<RemoteActorRef<A>> {
        let cache = self.cache.read();
        let entries = cache.get(name)?;
        // Return the first entry that downcasts to the right type.
        for e in entries {
            if let Some(r) = e.ref_any.downcast_ref::<RemoteActorRef<A>>() {
                return Some(r.clone());
            }
        }
        None
    }

    /// Evict all cache entries belonging to `peer_id`.
    #[expect(dead_code, reason = "unused in some build configs")]
    fn evict_peer(&self, peer_id: &PeerId) {
        let mut cache = self.cache.write();
        for entries in cache.values_mut() {
            entries.retain(|e| e.peer_id.as_ref() != Some(peer_id));
        }
        // Remove empty buckets.
        cache.retain(|_, v| !v.is_empty());
    }

    // ── Generic lookup with caching ───────────────────────────────────────────

    /// Look up an actor by DHT name, checking the cache first.
    pub async fn lookup_cached<A>(
        &self,
        name: &str,
    ) -> Result<Option<RemoteActorRef<A>>, kameo::error::RegistryError>
    where
        A: kameo::Actor + kameo::remote::RemoteActor + 'static + Send + Sync,
    {
        // Cache hit — zero network calls.
        if let Some(r) = self.get::<A>(name) {
            tracing::debug!(dht_name = %name, "cache hit");
            return Ok(Some(r));
        }

        // Cache miss — fall back to Kademlia (with Phase 1b retry).
        tracing::debug!(dht_name = %name, "cache miss, falling back to Kademlia");
        let result = self.inner.lookup_actor::<A>(name).await?;
        if let Some(ref r) = result {
            let peer_id = r.id().peer_id().copied();
            self.insert::<A>(name, peer_id, r.clone());
            tracing::debug!(dht_name = %name, "cached result from Kademlia lookup");
        }
        Ok(result)
    }

    // ── Background maintenance task ───────────────────────────────────────────

    #[expect(
        clippy::excessive_nesting,
        reason = "baseline debt; split, do not copy"
    )]
    fn spawn_cache_maintenance_task(&self) {
        let mut rx = self.inner.subscribe_peer_events();
        let cache = Arc::clone(&self.cache);

        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(PeerEvent::Expired(peer_id)) => {
                        // Evict all cache entries for this peer.
                        {
                            let mut c = cache.write();
                            for entries in c.values_mut() {
                                entries.retain(|e| e.peer_id.as_ref() != Some(&peer_id));
                            }
                            c.retain(|_, v| !v.is_empty());
                        }
                        log::debug!(
                            "CachedMeshTransport: evicted cache entries for expired peer {}",
                            peer_id
                        );
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    // ── Expose the inner MeshHandle ────────────────────────────────────────────

    /// The underlying [`MeshHandle`].
    pub fn handle(&self) -> &MeshHandle {
        &self.inner
    }
}

// ── CachedDynMeshTransport — public façade ────────────────────────────────────

/// Public wrapper that exposes the same interface as [`DynMeshTransport`] but
/// with an in-process cache in front of Kademlia.
///
/// Construct via [`CachedDynMeshTransport::new`], then use wherever a
/// `DynMeshTransport` is expected — both types expose the same set of methods.
pub struct CachedDynMeshTransport {
    cached: Arc<CachedMeshTransport>,
}

impl CachedDynMeshTransport {
    /// Wrap a [`MeshHandle`] with a cache layer.
    pub async fn new(handle: MeshHandle) -> Self {
        Self {
            cached: Arc::new(CachedMeshTransport::new(handle).await),
        }
    }

    // ── Forwarded non-generic methods (same as DynMeshTransport) ─────────────

    pub fn peer_id(&self) -> &PeerId {
        self.cached.inner.peer_id()
    }

    pub fn local_hostname(&self) -> &str {
        self.cached.inner.local_hostname()
    }

    pub fn is_peer_alive(&self, peer_id: &PeerId) -> bool {
        self.cached.inner.is_peer_alive(peer_id)
    }

    pub fn subscribe_peer_events(&self) -> broadcast::Receiver<PeerEvent> {
        self.cached.inner.subscribe_peer_events()
    }

    pub async fn register_actor<A>(&self, actor_ref: ActorRef<A>, name: impl Into<String>)
    where
        A: kameo::Actor + kameo::remote::RemoteActor,
    {
        self.cached
            .inner
            .register_actor(actor_ref, name.into())
            .await
    }

    /// Look up a [`ProviderHostActor`] — cache-first.
    pub async fn lookup_provider_host(
        &self,
        name: &str,
    ) -> Result<
        Option<RemoteActorRef<querymt_remote::ProviderHostActor>>,
        kameo::error::RegistryError,
    > {
        self.cached
            .lookup_cached::<querymt_remote::ProviderHostActor>(name)
            .await
    }

    /// Look up a [`RemoteNodeManager`] — cache-first.
    pub async fn lookup_node_manager(
        &self,
        name: &str,
    ) -> Result<
        Option<RemoteActorRef<super::node_manager::RemoteNodeManager>>,
        kameo::error::RegistryError,
    > {
        self.cached
            .lookup_cached::<super::node_manager::RemoteNodeManager>(name)
            .await
    }

    /// Look up a [`SessionActor`] — cache-first.
    pub async fn lookup_session(
        &self,
        name: &str,
    ) -> Result<
        Option<RemoteActorRef<crate::session_gateway::SessionGateway>>,
        kameo::error::RegistryError,
    > {
        self.cached
            .lookup_cached::<crate::session_gateway::SessionGateway>(name)
            .await
    }

    /// Generic lookup — cache-first.
    pub async fn lookup_actor<A>(
        &self,
        name: impl Into<String>,
    ) -> Result<Option<RemoteActorRef<A>>, kameo::error::RegistryError>
    where
        A: kameo::Actor + kameo::remote::RemoteActor + 'static + Send + Sync,
    {
        self.cached.lookup_cached::<A>(&name.into()).await
    }

    /// Generic lookup-all — delegates directly to inner (no cache).
    pub fn lookup_all_actors<A>(&self, name: impl Into<String>) -> kameo::remote::LookupStream<A>
    where
        A: kameo::Actor + kameo::remote::RemoteActor,
    {
        self.cached.inner.lookup_all_actors::<A>(name.into())
    }

    /// The underlying [`MeshHandle`].
    pub fn handle(&self) -> &MeshHandle {
        self.cached.handle()
    }
}

impl Clone for CachedDynMeshTransport {
    fn clone(&self) -> Self {
        Self {
            cached: Arc::clone(&self.cached),
        }
    }
}

impl std::fmt::Debug for CachedDynMeshTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedDynMeshTransport")
            .field("peer_id", self.cached.inner.peer_id())
            .finish_non_exhaustive()
    }
}
