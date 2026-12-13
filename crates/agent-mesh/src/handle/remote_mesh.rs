use super::*;
use crate::attachments::{CachedNodeEntry, RemoteNodeMetadataCache};
use crate::extension::Mesh;
use crate::mesh_provider::SessionProviderMeshExt as _;

#[allow(async_fn_in_trait)]
pub trait RemoteMeshExt {
    /// List discovered peers in the kameo mesh.
    ///
    /// Looks up all `RemoteNodeManager` instances registered under
    /// `"node_manager"` in the Kademlia DHT and calls `GetNodeInfo` on each.
    /// Requires a bootstrapped swarm (`--mesh` flag).
    ///
    /// Without a swarm or with no peers, returns an empty list.
    /// Returns a clone of the `MeshHandle` if the mesh is active.
    fn mesh(&self) -> Option<crate::MeshHandle>;
    /// The cache of node metadata by label.
    fn remote_node_cache(&self) -> Arc<RemoteNodeMetadataCache>;
    /// Activate the mesh by storing the `MeshHandle` returned by remote mesh bootstrap.
    ///
    /// Also propagates into `config.provider` so that sessions created by a
    /// `RemoteNodeManager` (which holds `Arc<AgentConfig>` with this provider)
    /// can route LLM calls through the mesh even though the mesh was bootstrapped
    /// after the config was built.
    #[allow(
        clippy::needless_pass_by_value,
        reason = "public API: the handle is a cheap bundle of `Arc`s that callers hand over"
    )]
    fn set_mesh(&self, mesh: crate::MeshHandle);
    fn clear_mesh(&self);
    /// The actor id of the gateway that serves the local session `session_id`
    /// on the mesh, which a peer addresses (tests only).
    #[cfg(any(test, feature = "test-support"))]
    async fn session_gateway_id(&self, session_id: &str) -> Option<kameo::actor::ActorId>;
    /// Enable/disable automatic mesh fallback for unpinned provider resolution.
    fn set_mesh_fallback(&self, enabled: bool);
    /// Bring the agent's mesh presence in line with the saved state, as a
    /// start does: publish this agent's mesh actors (and sessions) in every
    /// scope the mesh holds, and finish forgetting a leave saved but could
    /// not finish. Idempotent: what is published is read from the mesh's
    /// registrations, so a call only fills in what is missing.
    async fn ensure_mesh_published(&self, node_name: Option<String>) -> anyhow::Result<()>;
    /// Publish this agent in `scope`, unless the scope is no longer held. An
    /// iroh scope is published under its mesh's gate, in a task of its own,
    /// so it cannot interleave with a leave of that mesh nor stop half way.
    async fn publish_mesh_scope(
        &self,
        runtime: &crate::MeshRuntimeHandle,
        scope: &crate::scope::MeshScopeId,
    ) -> anyhow::Result<()>;
    /// Record the identity file the mesh is configured with (`None`: the
    /// default identity), whether or not the mesh runs.
    fn set_mesh_identity_file(&self, identity_file: Option<std::path::PathBuf>);
    /// Join the mesh of `invite` and publish this agent in it.
    ///
    /// The join runs to completion in a task of its own, holding the mesh's
    /// gate: a caller that stops waiting stops waiting, not the join, and
    /// no leave or second join of the mesh runs until it ends. A mesh joined
    /// already is not admitted again; it is only published where missing.
    async fn join_mesh_invite(
        &self,
        invite: crate::invite::SignedInviteGrant,
    ) -> anyhow::Result<crate::api::MeshJoinOutcome>;
    /// Leave a mesh this agent joined. Returns `left: false` when it is not
    /// an active member, and for a mesh it hosts (leaving would drop the
    /// invites and peers it serves). Membership is saved as left, so a
    /// restart does not restore it.
    ///
    /// The leave runs to completion in a task of its own, holding the mesh's
    /// gate (see [`Self::join_mesh_invite`]). It returns once the mesh
    /// runtime dropped the mesh's routes and closed connections to peers
    /// only it shared, so a listing right after no longer shows them;
    /// `unconfirmed` when the runtime did not confirm that in time (the
    /// saved leave stands).
    ///
    /// With `forget_peers`, the saved sharing of the mesh's confirmed members
    /// that no active mesh lists, and that are not reachable on the LAN, is
    /// removed too. The intent is saved with the leave: what cannot be
    /// removed now is retried when the agent starts. Leaving a left mesh
    /// again with `forget_peers` retries it at once.
    async fn leave_mesh_scope(
        &self,
        mesh_id: &str,
        forget_peers: bool,
    ) -> anyhow::Result<crate::api::MeshLeaveOutcome>;
    #[doc(hidden)]
    fn remote_node_info_timeout() -> std::time::Duration;
    #[doc(hidden)]
    fn remote_node_lookup_parallelism() -> usize;
    #[doc(hidden)]
    fn remote_node_cache_ttl() -> std::time::Duration;
    #[doc(hidden)]
    fn should_skip_stale_dht_record(scope: &crate::scope::MeshScopeId, is_peer_alive: bool)
    -> bool;
    #[doc(hidden)]
    fn stale_lan_probe_ttl() -> std::time::Duration;
    #[doc(hidden)]
    fn mark_cached_remote_node_unreachable(&self, cache_key: String, ttl: std::time::Duration);
    #[doc(hidden)]
    fn get_cached_remote_node(&self, cache_key: &str) -> Option<crate::NodeInfo>;
    #[doc(hidden)]
    fn is_remote_node_temporarily_unreachable(&self, cache_key: &str) -> bool;
}

impl RemoteMeshExt for LocalAgentHandle {
    // ── Remote session management (requires `remote` feature) ─────────────────

    fn mesh(&self) -> Option<crate::MeshHandle> {
        self.remote_state()
            .mesh
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn remote_node_cache(&self) -> Arc<RemoteNodeMetadataCache> {
        self.remote_state().node_cache.clone()
    }

    #[allow(
        clippy::needless_pass_by_value,
        reason = "public API: the handle is a cheap bundle of `Arc`s that callers hand over"
    )]
    fn set_mesh(&self, mesh: crate::MeshHandle) {
        self.set_mesh_local(mesh.clone());
        if let Some(roster) = querymt_agent_runtime::delegation::members::roster_of(self) {
            // Members built from now on join the mesh as they are built.
            roster
                .context()
                .set_member_mesh(Some(Arc::new(crate::peer_routing::MeshMembers(
                    mesh.clone(),
                ))));
        }
        for local in self.local_members() {
            local.set_mesh_local(mesh.clone());
        }
    }

    fn clear_mesh(&self) {
        self.clear_mesh_local();
        if let Some(roster) = querymt_agent_runtime::delegation::members::roster_of(self) {
            roster.context().set_member_mesh(None);
        }
        for local in self.local_members() {
            local.clear_mesh_local();
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    async fn session_gateway_id(&self, session_id: &str) -> Option<kameo::actor::ActorId> {
        self.registry
            .lock()
            .await
            .get(session_id)
            .and_then(|session| session.local())
            .and_then(|session| session.ext::<crate::session_gateway::GatewaySlot>())
            .and_then(|slot| slot.get())
            .map(|gateway| gateway.id())
    }

    fn set_mesh_fallback(&self, enabled: bool) {
        self.config.provider.set_mesh_fallback(enabled);
    }

    async fn ensure_mesh_published(&self, node_name: Option<String>) -> anyhow::Result<()> {
        let mesh = self.publish_held_mesh_scopes(node_name).await?;
        self.resume_mesh_forgetting(&mesh).await;
        Ok(())
    }

    async fn publish_mesh_scope(
        &self,
        runtime: &crate::MeshRuntimeHandle,
        scope: &crate::scope::MeshScopeId,
    ) -> anyhow::Result<()> {
        let mesh = runtime.as_mesh_handle().clone();
        let refs = self.local_mesh_refs(&mesh).await;
        let exports = Arc::clone(Mesh::of(self).exports());
        let gates = self.remote_state().join_gates.clone();
        let scope = scope.clone();
        let label = scope.to_string();
        tokio::spawn(async move {
            let _gate = match &scope {
                crate::MeshScopeId::Iroh { mesh_id } => {
                    Some(super::remote_connect::RemoteConnectGate::acquire(&gates, mesh_id).await)
                }
                _ => None,
            };
            // A scope left meanwhile stays unpublished.
            if mesh.active_scopes().contains(&scope) {
                publish_scope(&mesh, &refs, &exports, &scope).await;
            }
        })
        .await
        .map_err(|e| anyhow::anyhow!("publishing mesh scope {label} stopped: {e}"))
    }

    fn set_mesh_identity_file(&self, identity_file: Option<std::path::PathBuf>) {
        *self
            .remote_state()
            .identity_file
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = identity_file;
    }

    async fn join_mesh_invite(
        &self,
        invite: crate::invite::SignedInviteGrant,
    ) -> anyhow::Result<crate::api::MeshJoinOutcome> {
        let mesh = self
            .mesh()
            .ok_or_else(|| anyhow::anyhow!("mesh not bootstrapped"))?;
        let inviter_peer_id = invite.grant.inviter_peer_id.clone();
        let mesh_name = invite.grant.mesh_name.clone();
        let mesh_id = crate::invite::mesh_id_for(
            &invite.grant.inviter_peer_id,
            invite.grant.mesh_name.as_deref(),
        );
        self.publish_held_mesh_scopes(None).await?;
        let refs = self.local_mesh_refs(&mesh).await;
        let exports = Arc::clone(Mesh::of(self).exports());
        let gates = self.remote_state().join_gates.clone();
        let task_mesh = mesh.clone();
        let task_mesh_id = mesh_id.clone();
        let already_joined = tokio::spawn(async move {
            let (mesh, mesh_id) = (task_mesh, task_mesh_id);
            let _gate = super::remote_connect::RemoteConnectGate::acquire(&gates, &mesh_id).await;
            let scope = crate::MeshScopeId::Iroh {
                mesh_id: mesh_id.clone(),
            };
            let already_joined = mesh.joined_iroh_scopes().contains(&scope);
            if already_joined {
                // Saved as joined: hold the scope again from the saved peers
                // (the swarm takes it idempotently), without asking the
                // inviter, so a runtime that lost it gets it back.
                mesh.restore_iroh_scope(&mesh_id);
            } else {
                // Admission joins the scope with the inviter, the saved peers
                // and the peers the inviter named.
                crate::api::mesh::admit_via_invite_on_runtime(&mesh, &invite).await?;
            }
            publish_scope(&mesh, &refs, &exports, &scope).await;
            anyhow::Ok(already_joined)
        })
        .await
        .map_err(|e| anyhow::anyhow!("the join of mesh {mesh_id} stopped: {e}"))??;
        if !already_joined {
            self.set_mesh(mesh);
        }

        Ok(crate::api::MeshJoinOutcome {
            mesh_id,
            mesh_name,
            inviter_peer_id,
            already_joined,
        })
    }

    async fn leave_mesh_scope(
        &self,
        mesh_id: &str,
        forget_peers: bool,
    ) -> anyhow::Result<crate::api::MeshLeaveOutcome> {
        let Some(mesh) = self.mesh() else {
            return Ok(crate::api::MeshLeaveOutcome::default());
        };
        let gates = self.remote_state().join_gates.clone();
        let mesh_id = mesh_id.to_owned();
        let label = mesh_id.clone();
        tokio::spawn(async move {
            let _gate = super::remote_connect::RemoteConnectGate::acquire(&gates, &mesh_id).await;
            leave_mesh(&mesh, &mesh_id, forget_peers).await
        })
        .await
        .map_err(|e| anyhow::anyhow!("the leave of mesh {label} stopped: {e}"))?
    }

    fn remote_node_info_timeout() -> std::time::Duration {
        let default_ms = 3_000_u64;
        let timeout_ms = std::env::var("QUERYMT_REMOTE_NODE_INFO_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(default_ms);
        std::time::Duration::from_millis(timeout_ms)
    }

    fn remote_node_lookup_parallelism() -> usize {
        std::env::var("QUERYMT_REMOTE_NODE_LOOKUP_CONCURRENCY")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(8)
    }

    fn remote_node_cache_ttl() -> std::time::Duration {
        let default_ms = 10_000_u64;
        let ttl_ms = std::env::var("QUERYMT_REMOTE_NODE_CACHE_TTL_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(default_ms);
        std::time::Duration::from_millis(ttl_ms)
    }

    fn should_skip_stale_dht_record(
        scope: &crate::scope::MeshScopeId,
        is_peer_alive: bool,
    ) -> bool {
        !is_peer_alive && scope.is_iroh()
    }

    fn stale_lan_probe_ttl() -> std::time::Duration {
        let default_ms = 1_500_u64;
        let ttl_ms = std::env::var("QUERYMT_REMOTE_NODE_STALE_LAN_TTL_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(default_ms);
        std::time::Duration::from_millis(ttl_ms)
    }

    fn mark_cached_remote_node_unreachable(&self, cache_key: String, ttl: std::time::Duration) {
        self.remote_state().node_cache.by_label.write().insert(
            cache_key,
            CachedNodeEntry::Unreachable {
                expires_at: std::time::Instant::now() + ttl,
            },
        );
    }

    fn get_cached_remote_node(&self, cache_key: &str) -> Option<crate::NodeInfo> {
        let now = std::time::Instant::now();
        if let Some(entry) = self
            .remote_state()
            .node_cache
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

    fn is_remote_node_temporarily_unreachable(&self, cache_key: &str) -> bool {
        let now = std::time::Instant::now();
        if let Some(entry) = self
            .remote_state()
            .node_cache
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
}

pub(crate) trait RemoteMeshInternalExt {
    /// What the mesh extension keeps about sessions hosted on other nodes.
    fn remote_state(&self) -> Arc<crate::attachments::RemoteState>;
    /// The snapshot of the attachment of `session_id` (tests).
    #[cfg(test)]
    async fn test_remote_attachment(
        &self,
        session_id: &str,
    ) -> Option<crate::attachments::RemoteAttachmentSnapshot>;
    /// The generation of the attachment of `session_id` (tests).
    #[cfg(test)]
    async fn test_remote_attachment_id(&self, session_id: &str) -> Option<u64>;
    /// Takes the attachment of `session_id` out of the registry (tests).
    #[cfg(test)]
    async fn test_take_remote_attachment(
        &self,
        session_id: &str,
    ) -> Option<crate::attachments::InstalledRemoteAttachment>;
    /// Marks the attachments of `node` unverified (tests).
    #[cfg(test)]
    async fn test_mark_remote_attachments_unverified(&self, node: Option<&str>) -> usize;
    #[allow(
        clippy::needless_pass_by_value,
        reason = "mirrors `set_mesh`; the handle is a cheap bundle of `Arc`s"
    )]
    fn set_mesh_local(&self, mesh: crate::MeshHandle);
    fn clear_mesh_local(&self);
    /// Publish this agent in every scope the mesh holds. Unlike
    /// [`Self::ensure_mesh_published`] it forgets nothing: a join runs it,
    /// and must not forget the peers of the mesh it is joining again.
    async fn publish_held_mesh_scopes(
        &self,
        node_name: Option<String>,
    ) -> anyhow::Result<crate::MeshHandle>;
    /// The local mesh actors, spawned once and published per scope.
    async fn local_mesh_refs(&self, mesh: &crate::MeshHandle) -> crate::LocalMeshActorRefs;
    /// The mesh state file a mesh start with the configured identity uses.
    fn configured_mesh_state_path(&self) -> anyhow::Result<std::path::PathBuf>;
    /// Whether this agent's actors are published in the iroh mesh `mesh_id`.
    #[cfg(test)]
    fn mesh_scope_published(&self, mesh_id: &str) -> bool;
    /// The iroh meshes this agent is in now; `None` when mesh is not running.
    fn joined_mesh_ids(&self) -> Option<Vec<String>>;
    /// Finish the forgetting of left meshes whose leave saved it but could
    /// not complete it (a write failed, or the agent stopped first).
    async fn resume_mesh_forgetting(&self, mesh: &crate::MeshHandle);
    fn remote_request_timeout() -> std::time::Duration;
    fn peer_cache_key(peer_id: Option<libp2p::PeerId>, fallback_actor_id: u64) -> String;
    fn prune_expired_remote_node_cache_entry(&self, cache_key: &str);
    fn insert_cached_remote_node(&self, cache_key: String, info: crate::NodeInfo);
    /// Start (once per mesh) the task that marks remote attachments
    /// unverified when the connection to their owner is lost: the owner may
    /// have restarted or ended the event delivery meanwhile, and the holder
    /// gets no other signal. A lagged receiver may have missed any peer, so
    /// it marks every remote attachment.
    fn ensure_attachment_watch_task(&self, mesh: &crate::MeshHandle);
    fn ensure_remote_node_cache_invalidation_task(&self, mesh: &crate::MeshHandle);
}

impl RemoteMeshInternalExt for LocalAgentHandle {
    fn remote_state(&self) -> Arc<crate::attachments::RemoteState> {
        Mesh::of(self).remote().clone()
    }

    #[cfg(test)]
    async fn test_remote_attachment(
        &self,
        session_id: &str,
    ) -> Option<crate::attachments::RemoteAttachmentSnapshot> {
        let registry = self.registry.lock().await;
        self.remote_state()
            .attachments()
            .snapshot(&registry, session_id)
    }

    #[cfg(test)]
    async fn test_remote_attachment_id(&self, session_id: &str) -> Option<u64> {
        let _registry = self.registry.lock().await;
        self.remote_state().attachments().attachment_id(session_id)
    }

    #[cfg(test)]
    async fn test_take_remote_attachment(
        &self,
        session_id: &str,
    ) -> Option<crate::attachments::InstalledRemoteAttachment> {
        let mut registry = self.registry.lock().await;
        self.remote_state()
            .attachments()
            .take(&mut registry, session_id)
    }

    #[cfg(test)]
    async fn test_mark_remote_attachments_unverified(&self, node: Option<&str>) -> usize {
        let registry = self.registry.lock().await;
        self.remote_state()
            .attachments()
            .mark_unverified(&registry, node)
    }

    #[allow(
        clippy::needless_pass_by_value,
        reason = "mirrors `set_mesh`; the handle is a cheap bundle of `Arc`s"
    )]
    fn set_mesh_local(&self, mesh: crate::MeshHandle) {
        {
            let remote = self.remote_state();
            let mut current = remote.mesh.lock().unwrap_or_else(|e| e.into_inner());
            Mesh::of(self).exports().lock().set_mesh(Some(mesh.clone()));
            *current = Some(mesh.clone());
        }
        self.config.provider.set_mesh(Some(mesh.clone()));

        // Propagate to the model inventory for remote model enumeration.
        Mesh::of(self).models().set_mesh(mesh.clone());
        self.ensure_remote_node_cache_invalidation_task(&mesh);
    }

    fn clear_mesh_local(&self) {
        {
            let remote = self.remote_state();
            let mut current = remote.mesh.lock().unwrap_or_else(|e| e.into_inner());
            Mesh::of(self).exports().lock().set_mesh(None);
            *current = None;
        }
        self.config.provider.set_mesh(None);
        Mesh::of(self).models().clear_mesh();
    }

    async fn publish_held_mesh_scopes(
        &self,
        node_name: Option<String>,
    ) -> anyhow::Result<crate::MeshHandle> {
        if node_name.is_some() {
            *self
                .remote_state()
                .local_node_name
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = node_name;
        }

        let mesh = self
            .mesh()
            .ok_or_else(|| anyhow::anyhow!("mesh not bootstrapped"))?;
        let runtime = crate::MeshRuntimeHandle::from(mesh.clone());
        for scope in runtime.active_scopes() {
            self.publish_mesh_scope(&runtime, &scope).await?;
        }
        Ok(mesh)
    }

    async fn local_mesh_refs(&self, mesh: &crate::MeshHandle) -> crate::LocalMeshActorRefs {
        self.remote_state()
            .local_actor_refs
            .get_or_init(|| async {
                let node_name = self
                    .remote_state()
                    .local_node_name
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                crate::remote_setup::spawn_local_mesh_actors_with_name(self, mesh, node_name).await
            })
            .await
            .clone()
    }

    fn configured_mesh_state_path(&self) -> anyhow::Result<std::path::PathBuf> {
        let identity = self
            .remote_state()
            .identity_file
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Ok(querymt_remote::mesh_state_path(identity.as_deref())?)
    }

    #[cfg(test)]
    fn mesh_scope_published(&self, mesh_id: &str) -> bool {
        self.mesh().is_some_and(|mesh| {
            crate::remote_setup::local_mesh_actors_published(
                &mesh,
                &crate::MeshScopeId::Iroh {
                    mesh_id: mesh_id.to_string(),
                },
            )
        })
    }

    fn joined_mesh_ids(&self) -> Option<Vec<String>> {
        let runtime = crate::MeshRuntimeHandle::from(self.mesh()?);
        Some(
            runtime
                .joined_iroh_scopes()
                .into_iter()
                .filter_map(|scope| match scope {
                    crate::MeshScopeId::Iroh { mesh_id } => Some(mesh_id),
                    _ => None,
                })
                .collect(),
        )
    }

    async fn resume_mesh_forgetting(&self, mesh: &crate::MeshHandle) {
        let Some(store) = mesh.mesh_state_store().cloned() else {
            return;
        };
        let pending = store.read().forget_pending_mesh_ids();
        if pending.is_empty() {
            return;
        }
        let gates = self.remote_state().join_gates.clone();
        let mesh = mesh.clone();
        let _ = tokio::spawn(async move {
            for mesh_id in pending {
                let _gate =
                    super::remote_connect::RemoteConnectGate::acquire(&gates, &mesh_id).await;
                // A rejoin meanwhile cleared it.
                if !store.read().forget_pending_mesh_ids().contains(&mesh_id) {
                    continue;
                }
                let mut outcome = crate::api::MeshLeaveOutcome::default();
                if let Err(error) = forget_left_mesh_peers(&mesh, &mesh_id, &mut outcome).await {
                    log::warn!("cannot resume forgetting the peers of mesh {mesh_id}: {error}");
                    continue;
                }
                log::info!(
                    "resumed forgetting the peers of left mesh {mesh_id}: {} forgotten, {} failed",
                    outcome.forgotten_peers.len(),
                    outcome.failed_peers.len()
                );
            }
        })
        .await;
    }

    fn remote_request_timeout() -> std::time::Duration {
        let default_ms = 10_000_u64;
        let timeout_ms = std::env::var("QUERYMT_REMOTE_REQUEST_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(default_ms);
        std::time::Duration::from_millis(timeout_ms)
    }

    fn peer_cache_key(peer_id: Option<libp2p::PeerId>, fallback_actor_id: u64) -> String {
        if let Some(pid) = peer_id {
            format!("peer:{pid}")
        } else {
            format!("actor:{fallback_actor_id}")
        }
    }

    fn prune_expired_remote_node_cache_entry(&self, cache_key: &str) {
        let now = std::time::Instant::now();
        let state = self.remote_state();
        let mut guard = state.node_cache.by_label.write();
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

    fn insert_cached_remote_node(&self, cache_key: String, info: crate::NodeInfo) {
        let ttl = Self::remote_node_cache_ttl();
        self.remote_state().node_cache.by_label.write().insert(
            cache_key,
            CachedNodeEntry::Ready {
                info,
                expires_at: std::time::Instant::now() + ttl,
            },
        );
    }

    fn ensure_attachment_watch_task(&self, mesh: &crate::MeshHandle) {
        if self
            .remote_state()
            .attachment_watch_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        tokio::spawn(watch_attachments(
            mesh.subscribe_peer_events(),
            Arc::clone(&self.registry),
            self.remote_state(),
        ));
    }

    fn ensure_remote_node_cache_invalidation_task(&self, mesh: &crate::MeshHandle) {
        if self
            .remote_state()
            .node_cache
            .invalidation_task_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }

        let mut rx = mesh.subscribe_peer_events();
        let cache = Arc::clone(&self.remote_state().node_cache);
        let model_inventory = self.local_models();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(crate::mesh::PeerEvent::Discovered(peer_id))
                    | Ok(crate::mesh::PeerEvent::Expired(peer_id)) => {
                        let key = format!("peer:{peer_id}");
                        cache.by_label.write().remove(&key);
                        model_inventory.invalidate_remote().await;
                    }
                    Ok(crate::mesh::PeerEvent::ScopeJoined(_))
                    | Ok(crate::mesh::PeerEvent::ScopeLeft(_)) => {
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

/// Publish the local mesh actors and the session exports in `scope`, where
/// the mesh does not hold them already. The caller holds the scope's gate.
async fn publish_scope(
    mesh: &crate::MeshHandle,
    refs: &crate::LocalMeshActorRefs,
    exports: &crate::session_exports::ExportedSessions,
    scope: &crate::MeshScopeId,
) {
    if !crate::remote_setup::local_mesh_actors_published(mesh, scope) {
        crate::register_local_mesh_actor_scope(mesh, refs, scope).await;
    }
    let runtime = crate::MeshRuntimeHandle::from(mesh.clone());
    let registrations = exports.lock().publish_scope(&runtime, scope);
    for registration in registrations {
        let _ = registration.await;
    }
}

/// The leave of [`LocalAgentHandle::leave_mesh_scope`]; the caller holds the
/// mesh's gate.
async fn leave_mesh(
    mesh: &crate::MeshHandle,
    mesh_id: &str,
    forget_peers: bool,
) -> anyhow::Result<crate::api::MeshLeaveOutcome> {
    use crate::{MeshLocalRole, MeshStatus};
    use querymt_remote::ScopeTeardown;

    let status = mesh.mesh_state_store().and_then(|store| {
        store
            .read()
            .get(mesh_id)
            .filter(|entry| entry.role == MeshLocalRole::Member)
            .map(|entry| entry.status)
    });
    // Saving `Left` (with the intent to forget) and withdrawing what this
    // agent published under the mesh happen here; when the save fails
    // nothing changed.
    let pending = match status {
        Some(MeshStatus::Active) => mesh.begin_leave_iroh_scope(mesh_id, forget_peers)?,
        // Already left: a repeated leave only forgets again.
        Some(MeshStatus::Left) => None,
        // A mesh the runtime holds without a saved membership (a join the
        // inviter refused, in an older run of this code) is listed as
        // joined and keeps its peers, but has nothing saved to mark as
        // left. Drop it so it can be left without restarting the agent.
        _ => mesh.begin_abort_iroh_scope_join(mesh_id),
    };
    let mut outcome = crate::api::MeshLeaveOutcome {
        left: pending.is_some(),
        ..Default::default()
    };
    if forget_peers && (outcome.left || status == Some(MeshStatus::Left)) {
        forget_left_mesh_peers(mesh, mesh_id, &mut outcome).await?;
    }
    if let Some(pending) = pending {
        outcome.unconfirmed = pending.wait().await == ScopeTeardown::Unconfirmed;
    }
    Ok(outcome)
}

/// Forget the saved sharing of the confirmed members of `mesh_id` (now
/// left) that no active mesh lists and that are not reachable on the LAN or
/// through another mesh, recording which were forgotten and which could not
/// be. Peers that only an older saved list names keep their sharing: their
/// membership cannot be established. Each check that the peer is still known
/// only through left meshes is made in the same step as its removal, so a
/// join meanwhile keeps it.
///
/// The mesh is marked for forgetting (saved) before anything is removed, and
/// stays marked while some removal failed, so the next start retries it.
/// When that mark cannot be saved nothing is removed and the error is
/// returned (a leave saved before stands).
async fn forget_left_mesh_peers(
    mesh: &crate::MeshHandle,
    mesh_id: &str,
    outcome: &mut crate::api::MeshLeaveOutcome,
) -> anyhow::Result<()> {
    if let Some(state) = mesh.mesh_state_store() {
        state.write().set_forget_pending(mesh_id, true)?;
    }
    let candidates = mesh
        .mesh_state_store()
        .map(|store| store.read().peers_only_in(mesh_id))
        .unwrap_or_default();
    let store = mesh.quota_store();
    let host = querymt_remote::NodeId::from_peer_id(*mesh.peer_id());
    let left_scope = crate::MeshScopeId::Iroh {
        mesh_id: mesh_id.to_string(),
    };
    for peer in candidates {
        let Ok(node) = querymt_remote::NodeId::parse(&peer) else {
            continue;
        };
        if node == host {
            continue;
        }
        // Still reachable on the LAN or through another mesh. A route of
        // the left mesh itself, not torn down yet, does not count.
        if mesh
            .peer_route_scopes(node.as_peer_id())
            .iter()
            .any(|scope| scope != &left_scope)
        {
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
    if let Some(state) = mesh.mesh_state_store()
        && let Err(error) = state
            .write()
            .set_forget_pending(mesh_id, !outcome.failed_peers.is_empty())
    {
        log::warn!("cannot save the forgetting state of mesh {mesh_id}: {error}");
    }
    Ok(())
}

/// Mark attachments unverified as their owners' connections are lost (see
/// [`LocalAgentHandle::ensure_attachment_watch_task`]). Ends when the channel
/// closes, and then lets a later connect start the watch again.
pub(super) async fn watch_attachments(
    mut rx: tokio::sync::broadcast::Receiver<crate::mesh::PeerEvent>,
    registry: Arc<
        tokio::sync::Mutex<querymt_agent_runtime::agent::session_registry::SessionRegistry>,
    >,
    state: Arc<crate::attachments::RemoteState>,
) {
    let started = Arc::clone(&state.attachment_watch_started);
    loop {
        let node = match rx.recv().await {
            Ok(crate::mesh::PeerEvent::Expired(peer_id)) => Some(peer_id.to_string()),
            Ok(_) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => None,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                started.store(false, Ordering::SeqCst);
                break;
            }
        };
        let marked = {
            let registry = registry.lock().await;
            state
                .attachments()
                .mark_unverified(&registry, node.as_deref())
        };
        if marked > 0 {
            tracing::info!(
                node = node.as_deref().unwrap_or("all"),
                marked,
                "connection to owner lost; attachments will be verified on next use"
            );
        }
    }
}
