use super::*;

impl LocalAgentHandle {
    // ── Remote session management (requires `remote` feature) ─────────────────

    /// List discovered peers in the kameo mesh.
    ///
    /// Looks up all `RemoteNodeManager` instances registered under
    /// `"node_manager"` in the Kademlia DHT and calls `GetNodeInfo` on each.
    /// Requires a bootstrapped swarm (`--mesh` flag).
    ///
    /// Without a swarm or with no peers, returns an empty list.
    /// Returns a clone of the `MeshHandle` if the mesh is active.
    #[cfg(feature = "remote")]
    pub fn mesh(&self) -> Option<crate::agent::remote::MeshHandle> {
        self.mesh.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Activate the mesh by storing the `MeshHandle` returned by remote mesh bootstrap.
    ///
    /// Also propagates into `config.provider` so that sessions created by a
    /// `RemoteNodeManager` (which holds `Arc<AgentConfig>` with this provider)
    /// can route LLM calls through the mesh even though the mesh was bootstrapped
    /// after the config was built.
    #[cfg(feature = "remote")]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "public API: the handle is a cheap bundle of `Arc`s that callers hand over"
    )]
    pub fn set_mesh(&self, mesh: crate::agent::remote::MeshHandle) {
        self.set_mesh_local(mesh.clone());
        if let Some(roster) = self.config.roster() {
            // Members built from now on join the mesh as they are built.
            roster.context().set_mesh(Some(mesh.clone()));
        }
        for local in self.local_members() {
            local.set_mesh_local(mesh.clone());
        }
    }

    #[cfg(feature = "remote")]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "mirrors `set_mesh`; the handle is a cheap bundle of `Arc`s"
    )]
    pub(crate) fn set_mesh_local(&self, mesh: crate::agent::remote::MeshHandle) {
        {
            let mut current = self.mesh.lock().unwrap_or_else(|e| e.into_inner());
            self.session_exports.lock().set_mesh(Some(mesh.clone()));
            *current = Some(mesh.clone());
        }
        self.config.provider.set_mesh(Some(mesh.clone()));

        // Propagate to the session materializer for mesh-aware session creation
        self.session_materializer.set_mesh(mesh.clone());

        // Propagate to the model inventory for remote model enumeration.
        self.model_inventory.set_mesh(mesh.clone());
        self.ensure_remote_node_cache_invalidation_task(&mesh);
    }

    #[cfg(feature = "remote")]
    pub fn clear_mesh(&self) {
        self.clear_mesh_local();
        if let Some(roster) = self.config.roster() {
            roster.context().set_mesh(None);
        }
        for local in self.local_members() {
            local.clear_mesh_local();
        }
    }

    #[cfg(feature = "remote")]
    fn clear_mesh_local(&self) {
        {
            let mut current = self.mesh.lock().unwrap_or_else(|e| e.into_inner());
            self.session_exports.lock().set_mesh(None);
            *current = None;
        }
        self.config.provider.set_mesh(None);
        self.session_materializer.clear_mesh();
        self.model_inventory.clear_mesh();
    }

    /// Enable/disable automatic mesh fallback for unpinned provider resolution.
    #[cfg(feature = "remote")]
    pub fn set_mesh_fallback(&self, enabled: bool) {
        self.config.provider.set_mesh_fallback(enabled);
    }

    #[cfg(feature = "remote")]
    pub async fn ensure_mesh_published(&self, node_name: Option<String>) -> anyhow::Result<()> {
        if node_name.is_some() {
            *self
                .local_mesh_node_name
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = node_name;
        }

        let mesh = self
            .mesh()
            .ok_or_else(|| anyhow::anyhow!("mesh not bootstrapped"))?;
        self.local_mesh_actor_refs
            .get_or_init(|| async {
                let node_name = self
                    .local_mesh_node_name
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                crate::agent::remote::spawn_and_register_local_mesh_actors_with_name(
                    self, &mesh, node_name,
                )
                .await
            })
            .await;
        Ok(())
    }

    #[cfg(feature = "remote")]
    pub async fn publish_mesh_scope(
        &self,
        runtime: &crate::agent::remote::MeshRuntimeHandle,
        scope: &crate::agent::remote::scope::MeshScopeId,
    ) -> anyhow::Result<()> {
        self.ensure_mesh_published(None).await?;

        let should_publish = self
            .published_mesh_scopes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(scope.clone());
        if should_publish && let Some(refs) = self.local_mesh_actor_refs.get() {
            crate::agent::remote::register_local_mesh_actor_scope(
                runtime.as_mesh_handle(),
                refs,
                scope,
            )
            .await;
        }

        let registrations = self.session_exports.lock().publish_scope(runtime, scope);
        for registration in registrations {
            let _ = registration.await;
        }
        Ok(())
    }

    /// The iroh meshes this agent is in now; `None` when mesh is not running.
    #[cfg(feature = "remote")]
    pub(crate) fn joined_mesh_ids(&self) -> Option<Vec<String>> {
        let runtime = crate::agent::remote::MeshRuntimeHandle::from(self.mesh()?);
        Some(
            runtime
                .joined_iroh_scopes()
                .into_iter()
                .filter_map(|scope| match scope {
                    crate::agent::remote::MeshScopeId::Iroh { mesh_id } => Some(mesh_id),
                    _ => None,
                })
                .collect(),
        )
    }

    #[cfg(feature = "remote")]
    pub async fn join_mesh_invite(
        &self,
        invite: crate::agent::remote::invite::SignedInviteGrant,
    ) -> anyhow::Result<crate::api::MeshJoinOutcome> {
        let mesh = self
            .mesh()
            .ok_or_else(|| anyhow::anyhow!("mesh not bootstrapped"))?;
        let inviter_peer_id = invite.grant.inviter_peer_id.clone();
        let mesh_name = invite.grant.mesh_name.clone();
        let mesh_id = crate::agent::remote::invite::mesh_id_for(
            &invite.grant.inviter_peer_id,
            invite.grant.mesh_name.as_deref(),
        );
        // One join of a mesh at a time: a second one finds it joined.
        let _gate =
            super::remote_connect::RemoteConnectGate::acquire(&self.mesh_join_gates, &mesh_id)
                .await;
        let already_joined = self
            .joined_mesh_ids()
            .is_some_and(|joined| joined.contains(&mesh_id));

        if !already_joined {
            self.ensure_mesh_published(None).await?;
            // Admission joins the scope with the inviter, the saved peers and
            // the peers the inviter named.
            let mut mesh_for_admission = mesh.clone();
            crate::api::mesh::admit_via_invite_on_runtime(&mut mesh_for_admission, &invite).await?;

            self.set_mesh(mesh.clone());
            self.publish_mesh_scope(
                &crate::agent::remote::MeshRuntimeHandle::from(mesh.clone()),
                &crate::agent::remote::MeshScopeId::Iroh {
                    mesh_id: mesh_id.clone(),
                },
            )
            .await?;
        }

        Ok(crate::api::MeshJoinOutcome {
            mesh_id,
            mesh_name,
            inviter_peer_id,
            already_joined,
        })
    }

    /// Leave a mesh this agent joined. Returns `false` when it is not an
    /// active member, and for a mesh it hosts (leaving would drop the
    /// invites and peers it serves). Membership is saved as left, so a
    /// restart does not restore it.
    ///
    /// Returns once the mesh runtime dropped the mesh's routes and closed
    /// connections to peers only it shared, so a listing right after no
    /// longer shows them; `unconfirmed` when the runtime did not confirm
    /// that in time (the saved leave stands). With `forget_peers`, the saved
    /// sharing of those peers is removed too (peers still reachable another
    /// way are kept); the outcome names the forgotten peers and those that
    /// could not be forgotten. Leaving a left mesh again with `forget_peers`
    /// retries those (already forgotten peers have nothing left to remove).
    #[cfg(feature = "remote")]
    pub async fn leave_mesh_scope(
        &self,
        mesh_id: &str,
        forget_peers: bool,
    ) -> anyhow::Result<crate::api::MeshLeaveOutcome> {
        use crate::agent::remote::{MeshLocalRole, MeshStatus};
        use querymt_remote::ScopeTeardown;

        let Some(mesh) = self.mesh() else {
            return Ok(crate::api::MeshLeaveOutcome::default());
        };
        // Joins of the same mesh hold this gate: a rejoin cannot land between
        // reading the membership and dropping what the old one published.
        let _gate =
            super::remote_connect::RemoteConnectGate::acquire(&self.mesh_join_gates, mesh_id).await;
        let runtime = crate::agent::remote::MeshRuntimeHandle::from(mesh.clone());
        let status = runtime.mesh_state_store().and_then(|store| {
            store
                .read()
                .get(mesh_id)
                .filter(|entry| entry.role == MeshLocalRole::Member)
                .map(|entry| entry.status)
        });
        let teardown = match status {
            Some(MeshStatus::Active) => runtime.leave_iroh_scope_applied(mesh_id).await?,
            // Already left: a repeated leave only retries the forgetting.
            Some(MeshStatus::Left) => ScopeTeardown::NotHeld,
            // A mesh the runtime holds without a saved membership (a join the
            // inviter refused, in an older run of this code) is listed as
            // joined and keeps its peers, but has nothing saved to mark as
            // left. Drop it so it can be left without restarting the agent.
            _ => mesh.abort_iroh_scope_join_applied(mesh_id).await,
        };
        let retry = status == Some(MeshStatus::Left) && forget_peers;
        if !teardown.left() && !retry {
            return Ok(crate::api::MeshLeaveOutcome::default());
        }
        if teardown.left() {
            let scope = crate::agent::remote::MeshScopeId::Iroh {
                mesh_id: mesh_id.to_string(),
            };
            // A later re-join must publish the scope again.
            self.published_mesh_scopes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&scope);
            self.session_exports.lock().forget_scope(&scope);
        }

        let mut outcome = crate::api::MeshLeaveOutcome {
            left: teardown.left(),
            unconfirmed: teardown == ScopeTeardown::Unconfirmed,
            ..Default::default()
        };
        if forget_peers {
            Self::forget_left_mesh_peers(&mesh, mesh_id, &mut outcome).await;
        }
        Ok(outcome)
    }

    /// Forget the saved sharing of the peers only `mesh_id` (now left)
    /// shared, recording which were forgotten and which could not be. Each
    /// check that the peer is still known only through left meshes is made
    /// in the same step as its removal, so a join meanwhile keeps it.
    #[cfg(feature = "remote")]
    async fn forget_left_mesh_peers(
        mesh: &crate::agent::remote::MeshHandle,
        mesh_id: &str,
        outcome: &mut crate::api::MeshLeaveOutcome,
    ) {
        let candidates = mesh
            .mesh_state_store()
            .map(|store| store.read().peers_only_in(mesh_id))
            .unwrap_or_default();
        let store = mesh.quota_store();
        let host = querymt_remote::NodeId::from_peer_id(*mesh.peer_id());
        for peer in candidates {
            let Ok(node) = querymt_remote::NodeId::parse(&peer) else {
                continue;
            };
            // Still reachable on the LAN or through another mesh.
            if node == host || mesh.is_peer_alive(node.as_peer_id()) {
                continue;
            }
            let key = querymt_remote::peer_access::PeerGrantKey {
                host: host.clone(),
                peer: node,
            };
            match store.forget_left_mesh_peer(&key).await {
                Ok(true) => outcome.forgotten_peers.push(peer),
                Ok(false) => {}
                Err(error) => {
                    log::warn!("cannot forget the sharing of peer {peer}: {error}");
                    outcome.failed_peers.push(peer);
                }
            }
        }
    }

    #[cfg(feature = "remote")]
    #[doc(hidden)]
    pub fn remote_node_info_timeout() -> std::time::Duration {
        let default_ms = 3_000_u64;
        let timeout_ms = std::env::var("QUERYMT_REMOTE_NODE_INFO_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(default_ms);
        std::time::Duration::from_millis(timeout_ms)
    }

    #[cfg(feature = "remote")]
    pub(super) fn remote_request_timeout() -> std::time::Duration {
        let default_ms = 10_000_u64;
        let timeout_ms = std::env::var("QUERYMT_REMOTE_REQUEST_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(default_ms);
        std::time::Duration::from_millis(timeout_ms)
    }

    #[cfg(feature = "remote")]
    #[doc(hidden)]
    pub fn remote_node_lookup_parallelism() -> usize {
        std::env::var("QUERYMT_REMOTE_NODE_LOOKUP_CONCURRENCY")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(8)
    }

    #[cfg(feature = "remote")]
    #[doc(hidden)]
    pub fn remote_node_cache_ttl() -> std::time::Duration {
        let default_ms = 10_000_u64;
        let ttl_ms = std::env::var("QUERYMT_REMOTE_NODE_CACHE_TTL_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(default_ms);
        std::time::Duration::from_millis(ttl_ms)
    }

    #[cfg(feature = "remote")]
    #[doc(hidden)]
    pub fn should_skip_stale_dht_record(
        scope: &crate::agent::remote::scope::MeshScopeId,
        is_peer_alive: bool,
    ) -> bool {
        !is_peer_alive && scope.is_iroh()
    }

    #[cfg(feature = "remote")]
    #[doc(hidden)]
    pub fn stale_lan_probe_ttl() -> std::time::Duration {
        let default_ms = 1_500_u64;
        let ttl_ms = std::env::var("QUERYMT_REMOTE_NODE_STALE_LAN_TTL_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(default_ms);
        std::time::Duration::from_millis(ttl_ms)
    }

    #[cfg(feature = "remote")]
    #[doc(hidden)]
    pub fn mark_cached_remote_node_unreachable(&self, cache_key: String, ttl: std::time::Duration) {
        self.remote_node_cache.by_label.write().insert(
            cache_key,
            CachedNodeEntry::Unreachable {
                expires_at: std::time::Instant::now() + ttl,
            },
        );
    }

    #[cfg(feature = "remote")]
    pub(super) fn peer_cache_key(
        peer_id: Option<libp2p::PeerId>,
        fallback_actor_id: u64,
    ) -> String {
        if let Some(pid) = peer_id {
            format!("peer:{pid}")
        } else {
            format!("actor:{fallback_actor_id}")
        }
    }

    #[cfg(feature = "remote")]
    #[doc(hidden)]
    pub fn get_cached_remote_node(
        &self,
        cache_key: &str,
    ) -> Option<crate::agent::remote::NodeInfo> {
        let now = std::time::Instant::now();
        if let Some(entry) = self
            .remote_node_cache
            .by_label
            .read()
            .get(cache_key)
            .cloned()
        {
            match entry {
                CachedNodeEntry::Ready { info, expires_at } if expires_at > now => {
                    return Some(info);
                }
                CachedNodeEntry::Unreachable { .. } => return None,
                _ => {}
            }
        }

        self.prune_expired_remote_node_cache_entry(cache_key);
        None
    }

    #[cfg(feature = "remote")]
    #[doc(hidden)]
    pub fn is_remote_node_temporarily_unreachable(&self, cache_key: &str) -> bool {
        let now = std::time::Instant::now();
        if let Some(entry) = self
            .remote_node_cache
            .by_label
            .read()
            .get(cache_key)
            .cloned()
        {
            match entry {
                CachedNodeEntry::Unreachable { expires_at } if expires_at > now => return true,
                CachedNodeEntry::Unreachable { .. } | CachedNodeEntry::Ready { .. } => {}
            }
        }

        self.prune_expired_remote_node_cache_entry(cache_key);
        false
    }

    #[cfg(feature = "remote")]
    fn prune_expired_remote_node_cache_entry(&self, cache_key: &str) {
        let now = std::time::Instant::now();
        let mut guard = self.remote_node_cache.by_label.write();
        match guard.get(cache_key) {
            Some(CachedNodeEntry::Ready { expires_at, .. }) if *expires_at <= now => {
                guard.remove(cache_key);
            }
            Some(CachedNodeEntry::Unreachable { expires_at }) if *expires_at <= now => {
                guard.remove(cache_key);
            }
            _ => {}
        }
    }

    #[cfg(feature = "remote")]
    pub(super) fn insert_cached_remote_node(
        &self,
        cache_key: String,
        info: crate::agent::remote::NodeInfo,
    ) {
        let ttl = Self::remote_node_cache_ttl();
        self.remote_node_cache.by_label.write().insert(
            cache_key,
            CachedNodeEntry::Ready {
                info,
                expires_at: std::time::Instant::now() + ttl,
            },
        );
    }

    /// Start (once per mesh) the task that marks remote attachments
    /// unverified when the connection to their owner is lost: the owner may
    /// have restarted or ended the event delivery meanwhile, and the holder
    /// gets no other signal. A lagged receiver may have missed any peer, so
    /// it marks every remote attachment.
    #[cfg(feature = "remote")]
    pub(super) fn ensure_attachment_watch_task(&self, mesh: &crate::agent::remote::MeshHandle) {
        if self
            .attachment_watch_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        tokio::spawn(watch_attachments(
            mesh.subscribe_peer_events(),
            Arc::clone(&self.registry),
            Arc::clone(&self.attachment_watch_started),
        ));
    }

    #[cfg(feature = "remote")]
    pub(super) fn ensure_remote_node_cache_invalidation_task(
        &self,
        mesh: &crate::agent::remote::MeshHandle,
    ) {
        if self
            .remote_node_cache
            .invalidation_task_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }

        let mut rx = mesh.subscribe_peer_events();
        let cache = Arc::clone(&self.remote_node_cache);
        let model_inventory = self.model_inventory.clone();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(crate::agent::remote::mesh::PeerEvent::Discovered(peer_id))
                    | Ok(crate::agent::remote::mesh::PeerEvent::Expired(peer_id)) => {
                        let key = format!("peer:{peer_id}");
                        cache.by_label.write().remove(&key);
                        model_inventory.invalidate_remote().await;
                    }
                    Ok(crate::agent::remote::mesh::PeerEvent::ScopeJoined(_))
                    | Ok(crate::agent::remote::mesh::PeerEvent::ScopeLeft(_)) => {
                        cache.by_label.write().clear();
                        model_inventory.invalidate_remote().await;
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        cache.by_label.write().clear();
                        model_inventory.invalidate_remote().await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        cache
                            .invalidation_task_started
                            .store(false, Ordering::SeqCst);
                        break;
                    }
                }
            }
        });
    }
}

/// Mark attachments unverified as their owners' connections are lost (see
/// [`LocalAgentHandle::ensure_attachment_watch_task`]). Ends when the channel
/// closes, and then lets a later connect start the watch again.
#[cfg(feature = "remote")]
pub(super) async fn watch_attachments(
    mut rx: tokio::sync::broadcast::Receiver<crate::agent::remote::mesh::PeerEvent>,
    registry: Arc<tokio::sync::Mutex<crate::agent::session_registry::SessionRegistry>>,
    started: Arc<std::sync::atomic::AtomicBool>,
) {
    loop {
        let node = match rx.recv().await {
            Ok(crate::agent::remote::mesh::PeerEvent::Expired(peer_id)) => {
                Some(peer_id.to_string())
            }
            Ok(_) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => None,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                started.store(false, Ordering::SeqCst);
                break;
            }
        };
        let marked = registry
            .lock()
            .await
            .mark_remote_attachments_unverified(node.as_deref());
        if marked > 0 {
            tracing::info!(
                node = node.as_deref().unwrap_or("all"),
                marked,
                "connection to owner lost; attachments will be verified on next use"
            );
        }
    }
}
