//! The mesh as a `ModelSource` (design D6): the models of the peers, with the
//! per-peer catalog cache, the scopes, the time each node may take, the
//! passes shared between runtimes and the epoch and withdrawal counters of
//! the port's contract. The kernel's `ModelInventory` only asks the port.

use async_trait::async_trait;
use futures_util::stream::StreamExt;
use querymt_agent_runtime::extension::{
    ModelSource, RefreshBudget, RemoteModelAvailability, SourceRefresh, SourcedModel,
};
use querymt_remote::MeshRuntimeHandle;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The models of the peers of one runtime's mesh.
#[derive(Default)]
pub(crate) struct MeshModelSource {
    mesh: parking_lot::RwLock<Option<MeshRuntimeHandle>>,
    catalogs: parking_lot::Mutex<RemoteCatalogCache>,
    epoch: AtomicU64,
    withdrawals: AtomicU64,
}

/// The merged catalogs of the cache: the models and the reachability of each
/// node.
#[derive(Default)]
struct RemoteModelSnapshot {
    models: Vec<SourcedModel>,
    availability: std::collections::BTreeMap<String, RemoteModelAvailability>,
}

impl MeshModelSource {
    /// Sets the mesh whose peers are listed.
    pub(crate) fn set_mesh<M>(&self, mesh: M)
    where
        M: Into<MeshRuntimeHandle>,
    {
        let mesh = mesh.into();
        let mut current = self.mesh.write();
        // The epoch moves before a withdrawal is counted (the port's contract).
        self.epoch.fetch_add(1, Ordering::SeqCst);
        if current
            .as_ref()
            .is_some_and(|previous| previous.peer_id() != mesh.peer_id())
        {
            self.catalogs.lock().peers.clear();
            self.withdrawals.fetch_add(1, Ordering::SeqCst);
        }
        *current = Some(mesh);
    }

    /// The node left the mesh: its peers' models are withdrawn.
    pub(crate) fn clear_mesh(&self) {
        let mut current = self.mesh.write();
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.withdrawals.fetch_add(1, Ordering::SeqCst);
        *current = None;
        self.catalogs.lock().peers.clear();
    }

    /// The mesh whose peers are listed, if any.
    pub(crate) fn mesh(&self) -> Option<MeshRuntimeHandle> {
        self.mesh.read().clone()
    }

    fn remote_refresh_key(
        &self,
        mesh: &MeshRuntimeHandle,
        scopes: Vec<querymt_remote::MeshScopeId>,
        budget: RefreshBudget,
    ) -> RemoteRefreshKey {
        (
            *mesh.peer_id(),
            scopes,
            budget.node_timeout,
            budget.total_timeout,
            budget.concurrency,
            mesh.catalog_refresh_generation(),
        )
    }

    async fn query_remote_catalogs(
        mesh: &MeshRuntimeHandle,
        scopes: &[querymt_remote::MeshScopeId],
        budget: RefreshBudget,
    ) -> RemoteRefreshResult {
        use crate::RemoteNodeManager;
        let deadline = tokio::time::Instant::now() + budget.total_timeout;
        let local_peer = *mesh.peer_id();
        // Poll scopes concurrently and start bounded catalog queries as soon as a
        // node is yielded, without waiting for DHT provider discovery to finish.
        let discoveries = futures_util::stream::select_all(scopes.iter().map(|scope| {
            let scope = scope.clone();
            mesh.lookup_all_actors_scoped::<RemoteNodeManager>(&scope, "node_manager")
                .filter_map(move |entry| {
                    let node = match entry {
                        Ok(node_ref) => node_ref
                            .id()
                            .peer_id()
                            .copied()
                            .filter(|peer| *peer != local_peer)
                            .map(|peer| Ok((peer, scope.clone()))),
                        Err(error) => {
                            tracing::debug!(%scope, %error, "Remote node discovery failed");
                            Some(Err(RemoteCatalogFailure::Unavailable))
                        }
                    };
                    futures_util::future::ready(node)
                })
        }));
        let node_timeout = budget.node_timeout;
        collect_remote_catalogs(discoveries, |peer_id, discovered_scope| async move {
            // Query the scope that actually advertised this node before trying
            // other active scopes, so an unrelated DHT miss cannot consume its budget.
            let peer_scopes: Vec<_> = std::iter::once(discovered_scope.clone())
                .chain(scopes.iter().filter(|scope| **scope != discovered_scope).cloned()).collect();
            let query = Self::query_peer_catalog(mesh, peer_id, &peer_scopes, node_timeout);
            match tokio::time::timeout(node_timeout, query).await {
                Ok(outcome) => outcome,
                Err(_) => {
                    tracing::warn!(%peer_id, timeout_ms = node_timeout.as_millis(), "Remote catalog query timed out");
                    Err(RemoteCatalogFailure::TimedOut)
                }
            }
        }, budget.concurrency, deadline).await
    }

    async fn query_peer_catalog(
        mesh: &MeshRuntimeHandle,
        peer_id: libp2p::PeerId,
        scopes: &[querymt_remote::MeshScopeId],
        node_timeout: Duration,
    ) -> Result<Vec<SourcedModel>, RemoteCatalogFailure> {
        use querymt_remote::mesh_ingress::{SharingCallError, SharingRejection};
        use querymt_remote::request_timeout::{SharingAskError, ask};
        use querymt_remote::{GetProviderCatalog, ProviderCatalogActor, scoped_provider_catalog};
        let node_id = peer_id.to_string();
        let mut failure = RemoteCatalogFailure::Unavailable;
        for scope in scopes {
            let name = scoped_provider_catalog(scope, &peer_id);
            let catalog = match mesh
                .lookup_actor_no_retry_with_timeout::<ProviderCatalogActor>(name, node_timeout)
                .await
            {
                Ok(Some(catalog)) => catalog,
                Ok(None) => continue,
                Err(error) => {
                    if matches!(error, querymt_remote::RemoteLookupError::Timeout { .. }) {
                        failure = RemoteCatalogFailure::TimedOut;
                    }
                    tracing::warn!(%peer_id, %scope, %error, "ProviderCatalog lookup failed");
                    continue;
                }
            };
            if catalog.id().peer_id() != Some(&peer_id) {
                continue;
            }
            let snapshot = match ask::<_, _, querymt_remote::ProviderCatalogSnapshot, String>(
                mesh.as_mesh_handle(),
                &catalog,
                &GetProviderCatalog,
                node_timeout,
                node_timeout,
            )
            .await
            {
                Ok(snapshot) => snapshot,
                Err(SharingAskError::Sharing(SharingCallError::Rejected(
                    SharingRejection::Denied | SharingRejection::Changed,
                ))) => {
                    // A denial withdraws the last known catalog, unlike an unreachable peer.
                    return Ok(Vec::new());
                }
                Err(error) => {
                    if matches!(
                        error,
                        SharingAskError::Actor(kameo::error::RemoteSendError::ReplyTimeout)
                            | SharingAskError::Sharing(SharingCallError::Transport(
                                libp2p::request_response::OutboundFailure::Timeout
                            ))
                    ) {
                        failure = RemoteCatalogFailure::TimedOut;
                    }
                    tracing::warn!(%peer_id, %scope, %error, "GetProviderCatalog failed");
                    continue;
                }
            };
            let label = snapshot.node.node_label;
            return Ok(snapshot
                .providers
                .into_iter()
                .map(|entry| {
                    let model = entry.model.unwrap_or_else(|| "*".to_string());
                    let provider = entry.provider;
                    SourcedModel {
                        id: format!("{provider}/{model}"),
                        label: entry.label.unwrap_or_else(|| {
                            if model == "*" {
                                format!("{provider} (all models)")
                            } else {
                                model.clone()
                            }
                        }),
                        source: "catalog".into(),
                        provider,
                        model,
                        node_id: Some(node_id.clone()),
                        node_label: label.clone(),
                        family: entry.family,
                        quant: entry.quant,
                    }
                })
                .collect());
        }
        // Missing registration is not an authoritative empty catalog.
        Err(failure)
    }
}

#[async_trait]
impl ModelSource for MeshModelSource {
    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    fn withdrawals(&self) -> u64 {
        self.withdrawals.load(Ordering::SeqCst)
    }

    fn force_refresh(&self) {
        if let Some(mesh) = self.mesh() {
            mesh.invalidate_catalog_refreshes();
        }
    }

    async fn refresh(&self, budget: RefreshBudget) -> Option<SourceRefresh> {
        let epoch = self.epoch.load(Ordering::SeqCst);
        let Some(mesh) = self.mesh() else {
            return Some(SourceRefresh::empty(epoch));
        };
        let scopes = mesh.active_scopes();
        let key = self.remote_refresh_key(&mesh, scopes.clone(), budget);
        // All local agents share one in-flight network pass and its short-lived result.
        let result = shared_remote_refreshes()
            .get_with(key, async {
                Arc::new(Self::query_remote_catalogs(&mesh, &scopes, budget).await)
            })
            .await;
        let current = self.mesh.read();
        if self.epoch.load(Ordering::SeqCst) != epoch
            || current
                .as_ref()
                .is_none_or(|current| current.active_scopes() != scopes)
        {
            return None;
        }
        let mut cache = self.catalogs.lock();
        let snapshot = cache.merge(&scopes, &result, Instant::now());
        let retained = cache
            .peers
            .keys()
            .any(|peer| !result.catalogs.contains_key(peer));
        Some(
            SourceRefresh::of(epoch, snapshot.models)
                .with_availability(snapshot.availability)
                .counted(
                    result.timeout_count,
                    result.node_count,
                    !(result.incomplete || retained),
                ),
        )
    }
}

#[derive(Clone, Default)]
struct RemoteRefreshResult {
    catalogs: std::collections::HashMap<libp2p::PeerId, Vec<SourcedModel>>,
    unavailable: std::collections::HashSet<libp2p::PeerId>,
    timeout_count: usize,
    node_count: usize,
    incomplete: bool,
}

#[derive(Clone, Copy)]
enum RemoteCatalogFailure {
    TimedOut,
    Unavailable,
}

#[derive(Default)]
struct RemoteCatalogCache {
    scopes: Vec<querymt_remote::MeshScopeId>,
    peers: std::collections::HashMap<libp2p::PeerId, CachedRemoteCatalog>,
}

struct CachedRemoteCatalog {
    updated_at: Instant,
    models: Vec<SourcedModel>,
    availability: RemoteModelAvailability,
}

impl RemoteCatalogCache {
    fn merge(
        &mut self,
        scopes: &[querymt_remote::MeshScopeId],
        result: &RemoteRefreshResult,
        now: Instant,
    ) -> RemoteModelSnapshot {
        if self.scopes != scopes {
            self.peers.clear();
            self.scopes = scopes.to_vec();
        }
        // A successful empty catalog withdraws that peer's models. Missing or failed
        // queries retain the last good catalog for a bounded five-minute grace period.
        self.peers.retain(|_, catalog| {
            now.saturating_duration_since(catalog.updated_at) < Duration::from_secs(300)
        });
        for (peer, catalog) in &mut self.peers {
            if result.unavailable.contains(peer)
                || (!result.incomplete && !result.catalogs.contains_key(peer))
            {
                catalog.availability = RemoteModelAvailability::Unavailable;
            } else if catalog.availability != RemoteModelAvailability::Unavailable {
                // Incomplete discovery is not proof that an unqueried peer is down.
                catalog.availability = RemoteModelAvailability::Unknown;
            }
        }
        for (peer, models) in &result.catalogs {
            self.peers.insert(
                *peer,
                CachedRemoteCatalog {
                    updated_at: now,
                    models: models.clone(),
                    availability: RemoteModelAvailability::Available,
                },
            );
        }
        let mut peers: Vec<_> = self.peers.iter().collect();
        peers.sort_by_key(|(peer, _)| **peer);
        let mut snapshot = RemoteModelSnapshot::default();
        for (peer, catalog) in peers {
            snapshot
                .availability
                .insert(peer.to_string(), catalog.availability);
            for model in &catalog.models {
                if let Some(node_id) = &model.node_id {
                    snapshot
                        .availability
                        .insert(node_id.clone(), catalog.availability);
                }
                snapshot.models.push(model.clone());
            }
        }
        snapshot
    }
}

type RemoteRefreshKey = (
    libp2p::PeerId,
    Vec<querymt_remote::MeshScopeId>,
    Duration,
    Duration,
    usize,
    u64,
);

fn shared_remote_refreshes()
-> &'static moka::future::Cache<RemoteRefreshKey, Arc<RemoteRefreshResult>> {
    static CACHE: std::sync::OnceLock<
        moka::future::Cache<RemoteRefreshKey, Arc<RemoteRefreshResult>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        moka::future::Cache::builder()
            .max_capacity(64)
            .time_to_live(Duration::from_secs(1))
            .build()
    })
}

async fn collect_remote_catalogs<S, T, Q, F>(
    discoveries: S,
    query: Q,
    concurrency: usize,
    deadline: tokio::time::Instant,
) -> RemoteRefreshResult
where
    S: futures_util::Stream<Item = Result<(libp2p::PeerId, T), RemoteCatalogFailure>>,
    Q: Fn(libp2p::PeerId, T) -> F,
    F: std::future::Future<Output = Result<Vec<SourcedModel>, RemoteCatalogFailure>>,
{
    futures_util::pin_mut!(discoveries);
    let mut queries = futures_util::stream::FuturesUnordered::new();
    let mut seen = std::collections::HashSet::new();
    let mut discovery_done = false;
    let mut result = RemoteRefreshResult::default();
    while !discovery_done || !queries.is_empty() {
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => {
                result.timeout_count += queries.len() + usize::from(!discovery_done);
                result.incomplete = true;
                tracing::warn!(pending_nodes = queries.len(), discovery_incomplete = !discovery_done,
                    "Remote model refresh reached its global deadline");
                break;
            }
            Some((peer_id, outcome)) = queries.next(), if !queries.is_empty() => {
                match outcome {
                    Ok(models) => {
                        result.unavailable.remove(&peer_id);
                        result.catalogs.insert(peer_id, models);
                    }
                    Err(failure) => {
                        result.incomplete = true;
                        result.timeout_count += usize::from(matches!(failure, RemoteCatalogFailure::TimedOut));
                    }
                }
            }
            node = discoveries.next(), if !discovery_done && queries.len() < concurrency.max(1) => {
                match node {
                    Some(Ok((peer_id, node))) if seen.insert(peer_id) => {
                        result.node_count += 1;
                        // Failed or deadline-cancelled probes identify this peer, unlike discovery errors.
                        result.unavailable.insert(peer_id);
                        let future = query(peer_id, node);
                        queries.push(async move { (peer_id, future.await) });
                    }
                    Some(Err(failure)) => {
                        result.incomplete = true;
                        result.timeout_count += usize::from(matches!(failure, RemoteCatalogFailure::TimedOut));
                    }
                    Some(Ok(_)) => {}
                    None => { discovery_done = true; }
                }
            }
        }
    }
    // Dropping the owned stream and query futures cancels outstanding work.
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::future::join_all;
    use querymt::LLMParams;
    use querymt_agent_runtime::agent::agent_config::KernelContext;
    use querymt_agent_runtime::agent::agent_config_builder::AgentConfigBuilder;
    use querymt_agent_runtime::session::sqlite_storage::SqliteStorage;
    use querymt_agent_runtime::test_utils::helpers::empty_plugin_registry;

    async fn make_test_config() -> Arc<KernelContext> {
        let (registry, _temp_dir) = empty_plugin_registry().unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let llm = LLMParams::new().provider("mock").model("mock-model");
        let builder = AgentConfigBuilder::new(Arc::new(registry), storage, llm);
        Arc::new(builder.build())
    }

    fn remote_model(name: &str) -> SourcedModel {
        SourcedModel {
            id: name.into(),
            label: name.into(),
            source: "catalog".into(),
            provider: "test".into(),
            model: name.into(),
            node_id: Some("peer".into()),
            node_label: None,
            family: None,
            quant: None,
        }
    }

    fn test_peer() -> libp2p::PeerId {
        libp2p::identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id()
    }

    #[test]
    fn remote_catalogs_preserve_failures_and_expire_withdrawals_per_peer() {
        let mut cache = RemoteCatalogCache::default();
        let a = test_peer();
        let b = test_peer();
        let scopes = vec![querymt_remote::MeshScopeId::lan_default()];
        let now = Instant::now();
        let first = RemoteRefreshResult {
            catalogs: [(a, vec![remote_model("a")]), (b, vec![remote_model("b")])].into(),
            ..Default::default()
        };
        assert_eq!(cache.merge(&scopes, &first, now).models.len(), 2);
        let partial = RemoteRefreshResult {
            catalogs: [(a, vec![remote_model("new-a")])].into(),
            incomplete: true,
            ..Default::default()
        };
        let models = cache
            .merge(&scopes, &partial, now + Duration::from_secs(10))
            .models;
        assert_eq!(models.len(), 2);
        assert!(models.iter().any(|model| model.id == "new-a"));
        assert!(models.iter().any(|model| model.id == "b"));
        let empty = RemoteRefreshResult {
            catalogs: [(a, Vec::new())].into(),
            ..Default::default()
        };
        assert_eq!(
            cache
                .merge(&scopes, &empty, now + Duration::from_secs(20))
                .models
                .len(),
            1
        );
        assert!(
            cache
                .merge(
                    &scopes,
                    &RemoteRefreshResult::default(),
                    now + Duration::from_secs(301)
                )
                .models
                .is_empty()
        );
    }

    #[test]
    fn empty_peer_catalog_retains_reachability_without_model_rows() {
        let mut cache = RemoteCatalogCache::default();
        let peer = test_peer();
        let scopes = vec![querymt_remote::MeshScopeId::lan_default()];
        let now = Instant::now();
        let result = RemoteRefreshResult {
            catalogs: [(peer, Vec::new())].into(),
            ..Default::default()
        };
        let snapshot = cache.merge(&scopes, &result, now);
        assert!(snapshot.models.is_empty());
        assert_eq!(
            snapshot.availability[&peer.to_string()],
            RemoteModelAvailability::Available
        );
        let snapshot = cache.merge(
            &scopes,
            &RemoteRefreshResult {
                unavailable: [peer].into(),
                incomplete: true,
                ..Default::default()
            },
            now + Duration::from_secs(1),
        );
        assert!(snapshot.models.is_empty());
        assert_eq!(
            snapshot.availability[&peer.to_string()],
            RemoteModelAvailability::Unavailable
        );
        let snapshot = cache.merge(&scopes, &result, now + Duration::from_secs(2));
        assert_eq!(
            snapshot.availability[&peer.to_string()],
            RemoteModelAvailability::Available
        );
    }

    #[test]
    fn cached_availability_tracks_failure_partial_discovery_and_recovery_per_node() {
        let mut cache = RemoteCatalogCache::default();
        let a = test_peer();
        let b = test_peer();
        let scopes = vec![querymt_remote::MeshScopeId::lan_default()];
        let now = Instant::now();
        let model = |peer: libp2p::PeerId| SourcedModel {
            node_id: Some(peer.to_string()),
            ..remote_model("same-model")
        };
        let success = RemoteRefreshResult {
            catalogs: [(a, vec![model(a)]), (b, vec![model(b)])].into(),
            ..Default::default()
        };
        let snapshot = cache.merge(&scopes, &success, now);
        assert!(
            snapshot
                .availability
                .values()
                .all(|status| *status == RemoteModelAvailability::Available)
        );
        let partial = RemoteRefreshResult {
            catalogs: [(a, vec![model(a)])].into(),
            incomplete: true,
            ..Default::default()
        };
        let snapshot = cache.merge(&scopes, &partial, now + Duration::from_secs(1));
        assert_eq!(
            snapshot.availability[&a.to_string()],
            RemoteModelAvailability::Available
        );
        assert_eq!(
            snapshot.availability[&b.to_string()],
            RemoteModelAvailability::Unknown
        );
        let failed = RemoteRefreshResult {
            unavailable: [b].into(),
            ..partial
        };
        let snapshot = cache.merge(&scopes, &failed, now + Duration::from_secs(2));
        assert_eq!(snapshot.models.len(), 2, "failure retains the catalog");
        assert_eq!(
            snapshot.availability[&a.to_string()],
            RemoteModelAvailability::Available
        );
        assert_eq!(
            snapshot.availability[&b.to_string()],
            RemoteModelAvailability::Unavailable
        );
        let snapshot = cache.merge(
            &scopes,
            &RemoteRefreshResult {
                incomplete: true,
                ..Default::default()
            },
            now + Duration::from_secs(3),
        );
        assert_eq!(
            snapshot.availability[&b.to_string()],
            RemoteModelAvailability::Unavailable,
            "only a successful check restores a failed node"
        );
        let snapshot = cache.merge(&scopes, &success, now + Duration::from_secs(4));
        assert_eq!(
            snapshot.availability[&b.to_string()],
            RemoteModelAvailability::Available
        );
        let snapshot = cache.merge(
            &scopes,
            &RemoteRefreshResult::default(),
            now + Duration::from_secs(5),
        );
        assert_eq!(
            snapshot.availability[&b.to_string()],
            RemoteModelAvailability::Unavailable,
            "complete discovery no longer finds the node"
        );
        let snapshot = cache.merge(
            &scopes,
            &RemoteRefreshResult::default(),
            now + Duration::from_secs(305),
        );
        assert!(snapshot.models.is_empty());
        assert!(snapshot.availability.is_empty());
        cache.merge(&scopes, &success, now + Duration::from_secs(306));
        let snapshot = cache.merge(
            &[],
            &RemoteRefreshResult::default(),
            now + Duration::from_secs(307),
        );
        assert!(
            snapshot.availability.is_empty(),
            "leaving scopes drops availability too"
        );
    }

    #[test]
    fn leaving_scope_drops_its_cached_catalogs() {
        let mut cache = RemoteCatalogCache::default();
        let scopes = vec![querymt_remote::MeshScopeId::Iroh {
            mesh_id: "a".into(),
        }];
        let result = RemoteRefreshResult {
            catalogs: [(test_peer(), vec![remote_model("a")])].into(),
            ..Default::default()
        };
        assert_eq!(
            cache.merge(&scopes, &result, Instant::now()).models.len(),
            1
        );
        assert!(
            cache
                .merge(&[], &RemoteRefreshResult::default(), Instant::now())
                .models
                .is_empty()
        );
    }

    #[tokio::test]
    async fn global_deadline_counts_pending_nodes_and_cancels_queries() {
        let a = test_peer();
        let b = test_peer();
        let c = test_peer();
        let (sender, receiver) = tokio::sync::oneshot::channel::<()>();
        let discoveries =
            futures_util::stream::iter([Ok((a, Some(sender))), Ok((b, None)), Ok((c, None))]);
        let result = collect_remote_catalogs(
            discoveries,
            move |peer, sender| async move {
                let _sender = sender;
                if peer == b {
                    return Ok(vec![remote_model("b")]);
                }
                futures_util::future::pending().await
            },
            4,
            tokio::time::Instant::now() + Duration::from_millis(50),
        )
        .await;
        assert_eq!(result.node_count, 3);
        assert_eq!(result.catalogs.len(), 1);
        assert_eq!(result.timeout_count, 2);
        assert_eq!(result.unavailable, [a, c].into());
        assert!(result.incomplete);
        assert!(
            receiver.await.is_err(),
            "deadline must drop unfinished query futures"
        );
    }

    #[tokio::test]
    async fn catalog_failures_identify_only_queried_peers() {
        let a = test_peer();
        let b = test_peer();
        let result = collect_remote_catalogs(
            futures_util::stream::iter([
                Ok((a, ())),
                Err(RemoteCatalogFailure::Unavailable),
                Ok((b, ())),
            ]),
            |peer, ()| async move {
                if peer == a {
                    Ok(vec![remote_model("healthy")])
                } else {
                    Err(RemoteCatalogFailure::Unavailable)
                }
            },
            2,
            tokio::time::Instant::now() + Duration::from_secs(1),
        )
        .await;
        assert_eq!(result.unavailable, [b].into());
        assert!(result.catalogs.contains_key(&a));
        assert!(result.incomplete);
    }

    #[tokio::test]
    async fn slow_scope_discovery_does_not_starve_early_catalogs() {
        let peer = test_peer();
        // Each scope yields a healthy cached provider, then remains open until
        // after the refresh deadline. They must not delay its catalog query.
        let scopes = (0..4).map(|_| {
            futures_util::stream::iter([Ok((peer, ()))]).chain(futures_util::stream::pending())
        });
        let discoveries = futures_util::stream::select_all(scopes);
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let result = collect_remote_catalogs(
            discoveries,
            |_, ()| {
                calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                futures_util::future::ready(Ok(vec![remote_model("early")]))
            },
            2,
            tokio::time::Instant::now() + Duration::from_millis(50),
        )
        .await;
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(result.node_count, 1);
        assert_eq!(result.catalogs[&peer][0].id, "early");
        assert_eq!(
            result.timeout_count, 1,
            "unfinished discovery must be reported"
        );
        assert!(result.incomplete);
    }

    #[tokio::test]
    async fn catalog_pipeline_bounds_concurrency_and_deduplicates_peers() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let peers: Vec<_> = (0..6).map(|_| test_peer()).collect();
        let discoveries = futures_util::stream::iter(
            peers.iter().chain(peers.iter()).map(|peer| Ok((*peer, ()))),
        );
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let result = collect_remote_catalogs(
            discoveries,
            |_, ()| async {
                let current = active.fetch_add(1, Ordering::Relaxed) + 1;
                peak.fetch_max(current, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(5)).await;
                active.fetch_sub(1, Ordering::Relaxed);
                Ok(Vec::new())
            },
            2,
            tokio::time::Instant::now() + Duration::from_secs(2),
        )
        .await;
        assert_eq!(result.node_count, peers.len());
        assert_eq!(result.catalogs.len(), peers.len());
        assert_eq!(peak.load(Ordering::Relaxed), 2);
        assert!(!result.incomplete);
    }

    /// `get_snapshot` is read on a timer by some clients, so its span is a
    /// debug-level one: not exported at the default (info) level.
    #[tokio::test]
    async fn remote_refresh_is_single_flight_across_inventories() {
        let key = (
            test_peer(),
            vec![],
            Duration::from_secs(5),
            Duration::from_secs(30),
            10,
            0,
        );
        let count = std::sync::atomic::AtomicUsize::new(0);
        let jobs = (0..20).map(|_| {
            shared_remote_refreshes().get_with(key.clone(), async {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(20)).await;
                Arc::new(RemoteRefreshResult::default())
            })
        });
        join_all(jobs).await;
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn invalidation_bypasses_completed_and_in_flight_refreshes() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let budget = RefreshBudget {
            node_timeout: Duration::from_secs(5),
            total_timeout: Duration::from_secs(30),
            concurrency: 10,
        };

        let mesh = crate::test_helpers::fixtures::get_test_mesh().await;
        let config = make_test_config().await;
        let first_source = Arc::new(MeshModelSource::default());
        let second_source = Arc::new(MeshModelSource::default());
        let first = querymt_agent_providers::model_inventory::ModelInventory::new(config.clone());
        let second = querymt_agent_providers::model_inventory::ModelInventory::new(config);
        first.add_source(first_source.clone());
        second.add_source(second_source.clone());
        first_source.set_mesh(mesh.clone());
        second_source.set_mesh(mesh.clone());
        let first_mesh = first_source.mesh().unwrap();
        let second_mesh = second_source.mesh().unwrap();
        // Exercise the real invalidation entry points without launching network I/O.
        first.hold_remote_refresh_for_test().await;
        let count = AtomicUsize::new(0);
        for invalidate_while_running in [false, true] {
            // Isolate each case from previous results and other process-wide mesh tests.
            let scopes = vec![querymt_remote::MeshScopeId::Iroh {
                mesh_id: uuid::Uuid::now_v7().to_string(),
            }];
            let old_key = first_source.remote_refresh_key(&first_mesh, scopes.clone(), budget);
            let old = shared_remote_refreshes()
                .get_with(old_key, async {
                    if invalidate_while_running {
                        first.invalidate_all().await;
                    }
                    Arc::new(RemoteRefreshResult::default())
                })
                .await;
            if !invalidate_while_running {
                first.invalidate_remote().await;
            }
            let second_key = second_source.remote_refresh_key(&second_mesh, scopes.clone(), budget);
            let results = join_all((0..20).map(|_| {
                shared_remote_refreshes().get_with(second_key.clone(), async {
                    count.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Arc::new(RemoteRefreshResult::default())
                })
            }))
            .await;
            assert!(
                results.iter().all(|result| !Arc::ptr_eq(result, &old)),
                "invalidation must not reuse the completed pre-event result"
            );
            assert!(
                results
                    .iter()
                    .all(|result| Arc::ptr_eq(result, &results[0]))
            );
        }
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }
}
