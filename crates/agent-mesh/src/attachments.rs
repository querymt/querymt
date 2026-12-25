//! The mesh's state about sessions hosted on other nodes (design D9): the
//! remote attachments (the event relay, the owner's subscription and the
//! generation of each), the per-session connect gates and cooldowns, and the
//! cache of node metadata. It belongs to the mesh extension; the kernel's
//! `SessionRegistry` stores a remote session only as an
//! `Arc<dyn SessionEndpoint>` and knows nothing of what is here.
//!
//! An attachment is installed in, and taken out of, the registry together with
//! this state: the functions below take the registry (locked by the caller)
//! and the state's own lock is only ever taken after it.

use crate::actor_ref::RemoteSession;
use crate::event_relay::RemoteSessionDisconnect;
use crate::handle::remote_connect::{RemoteConnectCooldownMap, RemoteConnectGateMap};
use crate::scope::{MeshScopeId, scoped_event_relay};
use kameo::actor::{ActorRef, Spawn};
use querymt_agent_kernel::agent::session_registry::SessionRegistry;
use querymt_agent_kernel::error::AgentError;
use querymt_agent_kernel::extension::SessionEndpoint;
use querymt_remote::MeshRuntimeHandle;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tokio::sync::mpsc;

/// The mesh scope whose relay name an attachment uses: the preferred one when
/// it is active, else the first active scope.
pub(crate) fn select_relay_scope(
    active_scopes: &[MeshScopeId],
    preferred_scope: Option<MeshScopeId>,
) -> MeshScopeId {
    if let Some(preferred) = preferred_scope
        && active_scopes.contains(&preferred)
    {
        return preferred;
    }
    active_scopes
        .first()
        .cloned()
        .unwrap_or_else(MeshScopeId::lan_default)
}

/// The owner and the metadata an authorized live listing reported for a
/// session. The metadata only fills a first bookmark's empty fields.
#[derive(Debug, Clone)]
pub(crate) struct ListedSessionOwner {
    pub(crate) node_id: String,
    pub(crate) cwd: Option<String>,
    pub(crate) title: Option<String>,
}

/// What the mesh extension keeps about remote sessions.
pub(crate) struct RemoteState {
    attachments: parking_lot::Mutex<RemoteAttachments>,
    /// Receives the owner connection losses that attachments report; taken
    /// once by the task the runtime spawns for it.
    disconnect_rx: parking_lot::Mutex<Option<mpsc::UnboundedReceiver<RemoteSessionDisconnect>>>,
    /// Per-session single-flight gates for the remote connection coordinator
    /// (`remote_connect`), independent of the registry mutex so recovery never
    /// holds registry state across network work.
    pub(crate) connect_gates: RemoteConnectGateMap,
    pub(crate) connect_cooldowns: RemoteConnectCooldownMap,
    /// Per-mesh single-flight gates for `join_mesh_invite`: a second join of
    /// the same mesh waits for the first and then finds the mesh joined,
    /// instead of spending the invite again.
    pub(crate) join_gates: RemoteConnectGateMap,
    /// Whether the task that marks attachments unverified after a lost
    /// connection is running.
    pub(crate) attachment_watch_started: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) node_cache: Arc<RemoteNodeMetadataCache>,
    /// Recent owners observed in authorized live session listings. These are
    /// routing hints, not bookmarks or proof that the peer still grants access.
    pub(crate) listed_session_owners: moka::sync::Cache<String, ListedSessionOwner>,
    /// The mesh runtime of the handle, set after mesh bootstrap succeeds;
    /// `None` in local-only mode.
    pub(crate) mesh: std::sync::Mutex<Option<crate::MeshHandle>>,
    /// Keepalive refs for mesh-visible local actors so new scopes can
    /// re-register the existing node manager/provider host without respawning
    /// them.
    pub(crate) local_actor_refs: tokio::sync::OnceCell<crate::LocalMeshActorRefs>,
    pub(crate) local_node_name: std::sync::Mutex<Option<String>>,
    /// The runtime the local node manager answers for; set when the
    /// runtime's extensions start.
    pub(crate) owner_runtime: crate::node_manager::OwnerRuntime,
    /// The identity file the mesh is configured with (`None`: the default
    /// identity), known even while the mesh is off, so its saved state can be
    /// read from the file a start would use.
    pub(crate) identity_file: std::sync::Mutex<Option<std::path::PathBuf>>,
}

impl Default for RemoteState {
    fn default() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            attachments: parking_lot::Mutex::new(RemoteAttachments::new(tx)),
            disconnect_rx: parking_lot::Mutex::new(Some(rx)),
            connect_gates: Default::default(),
            connect_cooldowns: Default::default(),
            join_gates: Default::default(),
            attachment_watch_started: Default::default(),
            node_cache: Arc::new(RemoteNodeMetadataCache::new()),
            listed_session_owners: moka::sync::Cache::builder()
                .max_capacity(8_192)
                .time_to_live(std::time::Duration::from_secs(30 * 60))
                .build(),
            mesh: std::sync::Mutex::new(None),
            local_actor_refs: tokio::sync::OnceCell::new(),
            local_node_name: std::sync::Mutex::new(None),
            owner_runtime: Default::default(),
            identity_file: std::sync::Mutex::new(None),
        }
    }
}

impl RemoteState {
    /// The attachments. Take it after the registry's lock, never before.
    pub(crate) fn attachments(&self) -> parking_lot::MutexGuard<'_, RemoteAttachments> {
        self.attachments.lock()
    }

    /// What preparing an attachment needs, read without holding any lock
    /// across the preparation.
    pub(crate) fn prepare_context(
        &self,
        registry: &SessionRegistry,
    ) -> RemoteAttachmentPrepareContext {
        RemoteAttachmentPrepareContext {
            event_sink: registry.config.event_sink.clone(),
            disconnect_tx: Some(self.attachments.lock().disconnect_tx.clone()),
        }
    }

    /// Serves the connection losses that attachments report, until the
    /// registry is gone: the lost attachment, if still the installed one, is
    /// removed and released.
    pub(crate) fn spawn_disconnect_task(
        self: &Arc<Self>,
        registry: Arc<tokio::sync::Mutex<SessionRegistry>>,
    ) {
        let Some(mut rx) = self.disconnect_rx.lock().take() else {
            return;
        };
        let state = self.clone();
        tokio::spawn(async move {
            while let Some(disconnect) = rx.recv().await {
                let attachment = {
                    let mut registry = registry.lock().await;
                    state.attachments().invalidate_if_current(
                        &mut registry,
                        &disconnect.session_id,
                        disconnect.relay_actor_id,
                    )
                };
                let matched = attachment.is_some();
                let remote_actor_id = attachment
                    .as_ref()
                    .map(|value| value.remote_actor_id)
                    .unwrap_or(0);
                log::info!(
                    "remote disconnect: session_id={} node_id={} attachment_id={} remote_actor_id={} reason={} matched_current={}",
                    disconnect.session_id,
                    disconnect.remote_node_id.as_deref().unwrap_or(""),
                    disconnect.relay_actor_id,
                    remote_actor_id,
                    disconnect.reason,
                    matched,
                );
                if let Some(attachment) = attachment {
                    cleanup_installed_remote_attachment(attachment, false).await;
                }
            }
        });
    }
}

#[derive(Clone)]
struct RemoteRelayRegistration {
    /// The session the attachment reaches, which the registry holds as its
    /// endpoint.
    remote: Arc<RemoteSession>,
    relay_actor_id: u64,
    relay_dht_name: String,
    registered_relay_names: Vec<String>,
    relay_ref: ActorRef<crate::EventRelayActor>,
    mesh: Option<crate::MeshHandle>,
    matched_scope: Option<MeshScopeId>,
    /// Set when the connection to the owner was lost after the attachment was
    /// verified: the owner may have restarted or ended the event delivery.
    /// Cleared by a successful `VerifyAttachment`.
    unverified: bool,
    /// Counts the connection losses that marked this attachment, so a
    /// verification answered before a later loss does not clear its mark.
    outages: u64,
}

/// Read-only metadata for the currently installed remote attachment.
#[derive(Clone)]
pub(crate) struct RemoteAttachmentSnapshot {
    pub session_ref: Arc<dyn SessionEndpoint>,
    /// The same session, for the operations only a remote one has.
    pub remote: Arc<RemoteSession>,
    pub attachment_id: u64,
    pub remote_actor_id: u64,
    pub node_id: Option<String>,
    pub peer_label: String,
    pub matched_scope: Option<MeshScopeId>,
    /// The connection to the owner was lost since the attachment was last
    /// verified; it is checked before its next use.
    pub unverified: bool,
    /// Connection losses recorded for this attachment; passed back to
    /// [`RemoteAttachments::mark_verified`].
    pub outages: u64,
    /// Peer-scoped name of the attachment's event relay, as the owner holds it.
    pub relay_dht_name: String,
}

/// Fully prepared control + relay attachment which has not yet been published
/// in the registry. Preparation performs all remote work before commit.
pub(crate) struct PreparedRemoteAttachment {
    armed: bool,
    session_id: String,
    remote: Arc<RemoteSession>,
    relay_actor_id: u64,
    relay_dht_name: String,
    registered_relay_names: Vec<String>,
    relay_ref: ActorRef<crate::EventRelayActor>,
    mesh: Option<crate::MeshHandle>,
    matched_scope: Option<MeshScopeId>,
    /// The connection-loss count when preparation began. A loss recorded since
    /// then may have ended this candidate's owner connection after its health
    /// check, so it is installed unverified.
    observed_outage_epoch: Option<u64>,
}

impl PreparedRemoteAttachment {
    /// Record the [`RemoteAttachments::outage_epoch`] read before the
    /// candidate's owner was first contacted.
    pub(crate) fn observe_outages(&mut self, epoch: u64) {
        self.observed_outage_epoch = Some(epoch);
    }

    pub(crate) fn session_ref(&self) -> Arc<dyn SessionEndpoint> {
        self.remote.clone()
    }

    pub(crate) fn attachment_id(&self) -> u64 {
        self.relay_actor_id
    }
}

/// Complete installed attachment returned when ownership is removed. Cleanup
/// is deliberately asynchronous and must happen after releasing the registry
/// lock.
pub(crate) struct InstalledRemoteAttachment {
    pub(crate) session_id: String,
    pub(crate) remote: Arc<RemoteSession>,
    pub(crate) attachment_id: u64,
    pub(crate) remote_actor_id: u64,
    relay_dht_name: String,
    registered_relay_names: Vec<String>,
    relay_ref: ActorRef<crate::EventRelayActor>,
    mesh: Option<crate::MeshHandle>,
    matched_scope: Option<MeshScopeId>,
}

#[derive(Debug)]
pub(crate) struct RemoteAttachmentInstallConflict {
    pub(crate) expected_attachment_id: Option<u64>,
    pub(crate) current_attachment_id: Option<u64>,
}

#[derive(Clone)]
pub(crate) struct RemoteAttachmentPrepareContext {
    pub(crate) event_sink: Arc<querymt_agent_services::event_sink::EventSink>,
    pub(crate) disconnect_tx: Option<mpsc::UnboundedSender<RemoteSessionDisconnect>>,
}

/// The installed attachments, by session id.
pub(crate) struct RemoteAttachments {
    relays: HashMap<String, RemoteRelayRegistration>,
    disconnect_tx: mpsc::UnboundedSender<RemoteSessionDisconnect>,
    /// Counts recorded owner connection losses, whether or not an installed
    /// attachment was affected, so a candidate still being prepared notices.
    outage_epoch: u64,
}

impl RemoteAttachments {
    fn new(disconnect_tx: mpsc::UnboundedSender<RemoteSessionDisconnect>) -> Self {
        Self {
            relays: HashMap::new(),
            disconnect_tx,
            outage_epoch: 0,
        }
    }

    /// The number of owner connection losses recorded so far.
    pub(crate) fn outage_epoch(&self) -> u64 {
        self.outage_epoch
    }

    /// Attachment generation (relay actor id) of the currently installed
    /// remote attachment, if any. Used by the connection coordinator for
    /// generation-aware invalidation.
    pub(crate) fn attachment_id(&self, session_id: &str) -> Option<u64> {
        self.relays
            .get(session_id)
            .map(|registration| registration.relay_actor_id)
    }

    /// Snapshot the complete routing identity of the current attachment.
    pub(crate) fn snapshot(
        &self,
        registry: &SessionRegistry,
        session_id: &str,
    ) -> Option<RemoteAttachmentSnapshot> {
        let session_ref = registry.get(session_id)?.clone();
        let registration = self.relays.get(session_id)?;
        if !session_ref.is_remote() {
            return None;
        }
        let remote_actor_id = registration.remote.actor_ref.id().sequence_id();
        Some(RemoteAttachmentSnapshot {
            attachment_id: registration.relay_actor_id,
            remote_actor_id,
            node_id: session_ref.remote_node_id().map(str::to_owned),
            peer_label: session_ref.node_label().to_owned(),
            session_ref,
            remote: registration.remote.clone(),
            matched_scope: registration.matched_scope.clone(),
            unverified: registration.unverified,
            outages: registration.outages,
            relay_dht_name: registration.relay_dht_name.clone(),
        })
    }

    /// Mark the attachments whose owner is `node_id` as unverified. Returns
    /// how many were marked.
    pub(crate) fn mark_unverified(
        &mut self,
        registry: &SessionRegistry,
        node_id: Option<&str>,
    ) -> usize {
        self.outage_epoch += 1;
        let mut marked = 0;
        for (session_id, registration) in self.relays.iter_mut() {
            let Some(session) = registry.get(session_id).filter(|s| s.is_remote()) else {
                continue;
            };
            if node_id.is_some_and(|node| session.remote_node_id() != Some(node)) {
                continue;
            }
            registration.outages += 1;
            if !registration.unverified {
                registration.unverified = true;
                marked += 1;
            }
        }
        marked
    }

    /// Clear the unverified flag of generation `attachment_id`, if it is
    /// still the installed one and no connection loss was recorded since the
    /// snapshot (`outages`) the verification started from.
    pub(crate) fn mark_verified(
        &mut self,
        session_id: &str,
        attachment_id: u64,
        outages: u64,
    ) -> bool {
        if let Some(registration) = self.relays.get_mut(session_id)
            && registration.relay_actor_id == attachment_id
            && registration.outages == outages
        {
            registration.unverified = false;
            return true;
        }
        false
    }

    /// Atomically install a prepared attachment if the generation observed by
    /// the preparer is still current. `None` means no attachment was observed.
    pub(crate) fn install(
        &mut self,
        registry: &mut SessionRegistry,
        mut prepared: PreparedRemoteAttachment,
        expected_attachment_id: Option<u64>,
    ) -> Result<
        Option<InstalledRemoteAttachment>,
        Box<(PreparedRemoteAttachment, RemoteAttachmentInstallConflict)>,
    > {
        let current_attachment_id = self.attachment_id(&prepared.session_id);
        if current_attachment_id != expected_attachment_id
            || registry
                .get(&prepared.session_id)
                .is_some_and(|session_ref| !session_ref.is_remote())
        {
            return Err(Box::new((
                prepared,
                RemoteAttachmentInstallConflict {
                    expected_attachment_id,
                    current_attachment_id,
                },
            )));
        }

        // A connection loss recorded while the candidate was prepared may
        // have ended its owner connection after the health check.
        let lost_meanwhile = prepared
            .observed_outage_epoch
            .is_some_and(|epoch| epoch != self.outage_epoch);
        let session_id = prepared.session_id.clone();
        let old = self.take_if_current(registry, &session_id, expected_attachment_id);
        registry.insert(session_id.clone(), prepared.remote.clone());
        self.relays.insert(
            session_id,
            RemoteRelayRegistration {
                remote: prepared.remote.clone(),
                relay_actor_id: prepared.relay_actor_id,
                relay_dht_name: prepared.relay_dht_name.clone(),
                registered_relay_names: prepared.registered_relay_names.clone(),
                relay_ref: prepared.relay_ref.clone(),
                mesh: prepared.mesh.clone(),
                matched_scope: prepared.matched_scope.clone(),
                unverified: lost_meanwhile,
                outages: u64::from(lost_meanwhile),
            },
        );
        prepared.armed = false;
        Ok(old)
    }

    /// Remove an attachment only if it still matches the supplied generation.
    pub(crate) fn invalidate_if_current(
        &mut self,
        registry: &mut SessionRegistry,
        session_id: &str,
        attachment_id: u64,
    ) -> Option<InstalledRemoteAttachment> {
        self.take_if_current(registry, session_id, Some(attachment_id))
    }

    /// Remove the current remote attachment from registry ownership.
    pub(crate) fn take(
        &mut self,
        registry: &mut SessionRegistry,
        session_id: &str,
    ) -> Option<InstalledRemoteAttachment> {
        let attachment_id = self.attachment_id(session_id)?;
        self.take_if_current(registry, session_id, Some(attachment_id))
    }

    /// For a deleted session: take its remote attachment (the caller releases
    /// it), or else drop whatever entry the session still has.
    pub(crate) fn take_or_remove(
        &mut self,
        registry: &mut SessionRegistry,
        session_id: &str,
    ) -> Option<InstalledRemoteAttachment> {
        let attachment = self.take(registry, session_id);
        if attachment.is_none() {
            registry.remove(session_id);
        }
        attachment
    }

    fn take_if_current(
        &mut self,
        registry: &mut SessionRegistry,
        session_id: &str,
        expected_attachment_id: Option<u64>,
    ) -> Option<InstalledRemoteAttachment> {
        if self.attachment_id(session_id) != expected_attachment_id {
            return None;
        }
        registry.get(session_id)?;
        let registration = self.relays.remove(session_id)?;
        registry.remove(session_id);
        let remote_actor_id = registration.remote.actor_ref.id().sequence_id();
        Some(InstalledRemoteAttachment {
            session_id: session_id.to_string(),
            remote: registration.remote,
            attachment_id: registration.relay_actor_id,
            remote_actor_id,
            relay_dht_name: registration.relay_dht_name,
            registered_relay_names: registration.registered_relay_names,
            relay_ref: registration.relay_ref,
            mesh: registration.mesh,
            matched_scope: registration.matched_scope,
        })
    }
}

impl Drop for PreparedRemoteAttachment {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(mesh) = &self.mesh {
            mesh.inbound_router().withdraw_actor(self.relay_ref.id());
            let runtime = MeshRuntimeHandle::from(mesh.clone());
            for name in &self.registered_relay_names {
                runtime.deregister_actor(name);
            }
        }
        self.relay_ref.kill();
    }
}

/// Prepare a complete remote attachment without holding the registry lock.
/// The caller must either install the returned value or abort it.
pub(crate) async fn prepare_remote_attachment(
    context: RemoteAttachmentPrepareContext,
    session_id: String,
    remote_ref: kameo::actor::RemoteActorRef<crate::session_gateway::SessionGateway>,
    peer_label: String,
    mesh: Option<crate::MeshHandle>,
    preferred_scope: Option<MeshScopeId>,
    remote_node_id: Option<String>,
) -> Result<PreparedRemoteAttachment, AgentError> {
    use crate::EventRelayActor;

    let remote = Arc::new(RemoteSession {
        actor_ref: remote_ref.clone(),
        peer_label: peer_label.clone(),
        remote_node_id: remote_node_id.clone(),
        mesh: mesh.clone().map(Arc::new),
        session_id: session_id.clone(),
    });
    let relay_ref = EventRelayActor::spawn(
        EventRelayActor::new(
            context.event_sink,
            session_id.clone(),
            peer_label,
            remote_node_id,
            context.disconnect_tx,
        )
        .with_gap_source(remote.clone()),
    );
    let relay_actor_id = relay_ref.id().sequence_id();
    let mut candidate = PreparedRemoteAttachment {
        armed: true,
        session_id,
        remote,
        relay_actor_id,
        relay_dht_name: String::new(),
        registered_relay_names: Vec::new(),
        relay_ref,
        mesh,
        matched_scope: None,
        observed_outage_epoch: None,
    };

    if let Some(mesh) = candidate.mesh.clone() {
        let runtime = MeshRuntimeHandle::from(mesh.clone());
        let active_scopes = runtime.active_scopes();
        let selected_scope = select_relay_scope(&active_scopes, preferred_scope);
        candidate.relay_dht_name = format!(
            "{}::{}",
            scoped_event_relay(&selected_scope, &candidate.session_id, mesh.peer_id()),
            candidate.relay_actor_id
        );
        candidate.matched_scope = Some(selected_scope);
        candidate
            .registered_relay_names
            .reserve(active_scopes.len());
        for scope in &active_scopes {
            // A generation-specific name lets an old attachment be cleaned up
            // after commit without deregistering the replacement relay.
            let name = format!(
                "{}::{}",
                scoped_event_relay(scope, &candidate.session_id, mesh.peer_id()),
                candidate.relay_actor_id
            );
            candidate.registered_relay_names.push(name);
        }
    } else {
        candidate.relay_dht_name = format!(
            "event_relay::{}::local::{}",
            candidate.session_id, candidate.relay_actor_id
        );
    }

    if let Some(mesh) = candidate.mesh.as_ref() {
        let router = mesh.inbound_router();
        let owner = remote_ref
            .id()
            .peer_id()
            .copied()
            .ok_or(AgentError::MeshAccessDenied)?;
        crate::remote_actor_impl::register_session_relay(
            router,
            &candidate.relay_ref,
            owner,
            &candidate.session_id,
        );
    }
    let relay_remote_ref = candidate.relay_ref.into_remote_ref().await;
    if let Err(error) = candidate
        .remote
        .subscribe_events_direct(
            candidate.relay_actor_id,
            relay_remote_ref,
            candidate.relay_dht_name.clone(),
        )
        .await
    {
        log::warn!(
            "remote attachment event subscription failed for {} (attachment_id={}): {}",
            candidate.session_id,
            candidate.relay_actor_id,
            error
        );
        let unavailable = error.data.as_ref().is_some_and(|data| {
            data.get("category").and_then(serde_json::Value::as_str) == Some("remote_transport")
                && data.get("kind").and_then(serde_json::Value::as_str) == Some("actor_unavailable")
        });
        // An owner that refused the subscription holds nothing to
        // unsubscribe; only an uncertain outcome (timeout, transport) may
        // have left a forwarder behind.
        let denied = crate::error_mapping::is_acp_mesh_access_denied(&error);
        cleanup_attachment_parts(candidate.cleanup_parts(), !unavailable && !denied).await;
        candidate.armed = false;
        if denied {
            return Err(AgentError::MeshAccessDenied);
        }
        return Err(AgentError::RemoteActor(format!(
            "failed to subscribe remote session events: {error}"
        )));
    }

    // Attachment liveness is verified on next use, not by actor links.
    // Do not publish the relay until the owner accepts its subscription.
    if let Some(mesh) = candidate.mesh.clone() {
        let runtime = MeshRuntimeHandle::from(mesh);
        for name in &candidate.registered_relay_names {
            runtime
                .register_actor(candidate.relay_ref.clone(), name.clone())
                .await;
        }
    }
    Ok(candidate)
}

/// Tear down a candidate which never became registry-owned.
pub(crate) async fn abort_prepared_remote_attachment(mut candidate: PreparedRemoteAttachment) {
    cleanup_attachment_parts(candidate.cleanup_parts(), true).await;
    candidate.armed = false;
}

/// Clean up a removed/replaced attachment without touching registry state or
/// durable bookmark identity.
pub(crate) async fn cleanup_installed_remote_attachment(
    attachment: InstalledRemoteAttachment,
    notify_remote: bool,
) {
    let matched_scope = attachment.matched_scope.clone();
    cleanup_attachment_parts(attachment.cleanup_parts(), notify_remote).await;
    log::debug!(
        "remote attachment resources released for {} (scope={:?})",
        attachment.session_id,
        matched_scope
    );
}

/// Cleanup-relevant view of an attachment, shared by prepared (never
/// installed) and installed attachments so the cleanup routine takes a single
/// borrowed argument instead of eight positional ones.
struct RemoteAttachmentCleanupParts<'a> {
    session_id: &'a str,
    remote: &'a RemoteSession,
    attachment_id: u64,
    relay_dht_name: &'a str,
    registered_relay_names: &'a [String],
    relay_ref: &'a ActorRef<crate::EventRelayActor>,
    mesh: Option<&'a crate::MeshHandle>,
}

#[expect(
    clippy::multiple_inherent_impl,
    reason = "baseline debt; split, do not copy"
)]
impl PreparedRemoteAttachment {
    fn cleanup_parts(&self) -> RemoteAttachmentCleanupParts<'_> {
        RemoteAttachmentCleanupParts {
            session_id: &self.session_id,
            remote: &self.remote,
            attachment_id: self.relay_actor_id,
            relay_dht_name: &self.relay_dht_name,
            registered_relay_names: &self.registered_relay_names,
            relay_ref: &self.relay_ref,
            mesh: self.mesh.as_ref(),
        }
    }
}

impl InstalledRemoteAttachment {
    fn cleanup_parts(&self) -> RemoteAttachmentCleanupParts<'_> {
        RemoteAttachmentCleanupParts {
            session_id: &self.session_id,
            remote: &self.remote,
            attachment_id: self.attachment_id,
            relay_dht_name: &self.relay_dht_name,
            registered_relay_names: &self.registered_relay_names,
            relay_ref: &self.relay_ref,
            mesh: self.mesh.as_ref(),
        }
    }
}

async fn cleanup_attachment_parts(parts: RemoteAttachmentCleanupParts<'_>, notify_remote: bool) {
    let RemoteAttachmentCleanupParts {
        session_id,
        remote,
        attachment_id,
        relay_dht_name,
        registered_relay_names,
        relay_ref,
        mesh,
    } = parts;
    if notify_remote
        && let Err(error) = remote
            .unsubscribe_events(attachment_id, relay_dht_name.to_string())
            .await
    {
        log::warn!(
            "remote attachment cleanup: unsubscribe failed for {} (attachment_id={}): {}",
            session_id,
            attachment_id,
            error
        );
    }

    if let Some(mesh) = mesh {
        mesh.inbound_router().withdraw_actor(relay_ref.id());
        let runtime = MeshRuntimeHandle::from(mesh.clone());
        for name in registered_relay_names {
            runtime.deregister_actor(name);
        }
    }
    relay_ref.kill();
    log::info!(
        "remote attachment cleanup complete for {} (attachment_id={}, remote_actor_id={}, node_id={}, peer_label={})",
        session_id,
        attachment_id,
        remote.actor_ref.id().sequence_id(),
        remote.remote_node_id.as_deref().unwrap_or(""),
        remote.peer_label,
    );
}

#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum CachedNodeEntry {
    Ready {
        info: crate::NodeInfo,
        expires_at: std::time::Instant,
    },
    Unreachable {
        expires_at: std::time::Instant,
    },
}

#[derive(Debug)]
#[doc(hidden)]
pub struct RemoteNodeMetadataCache {
    pub by_label: parking_lot::RwLock<std::collections::HashMap<String, CachedNodeEntry>>,
    pub(crate) invalidation_task_started: AtomicBool,
}

impl RemoteNodeMetadataCache {
    pub(crate) fn new() -> Self {
        Self {
            by_label: parking_lot::RwLock::new(std::collections::HashMap::new()),
            invalidation_task_started: AtomicBool::new(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt_agent_kernel::agent::session_registry::fixtures::RegistryFixture;

    #[test]
    fn select_relay_scope_uses_preferred_scope_when_present() {
        let scopes = vec![
            MeshScopeId::lan_default(),
            MeshScopeId::Iroh {
                mesh_id: "team-a".to_string(),
            },
        ];
        let selected = select_relay_scope(
            &scopes,
            Some(MeshScopeId::Iroh {
                mesh_id: "team-a".to_string(),
            }),
        );
        assert_eq!(
            selected,
            MeshScopeId::Iroh {
                mesh_id: "team-a".to_string()
            }
        );
    }

    #[test]
    fn select_relay_scope_falls_back_to_first_scope_when_preferred_missing() {
        let scopes = vec![
            MeshScopeId::lan_default(),
            MeshScopeId::Iroh {
                mesh_id: "team-a".to_string(),
            },
        ];
        let selected = select_relay_scope(
            &scopes,
            Some(MeshScopeId::Iroh {
                mesh_id: "other".to_string(),
            }),
        );
        assert_eq!(selected, MeshScopeId::lan_default());
    }

    /// Installs a remote session of `node` under `session_id` with a relay
    /// registration, as an installed attachment. A remote reference needs a
    /// bootstrapped swarm.
    async fn install_test_registration(
        fixture: &mut RegistryFixture,
        state: &RemoteState,
        session_id: &str,
        node: Option<&str>,
    ) -> u64 {
        let remote_ref = crate::test_helpers::fixtures::serve_session(
            crate::test_helpers::fixtures::get_test_mesh().await,
            &fixture.spawn_actor(),
            &fixture.registry.config,
            "test-session",
        )
        .into_remote_ref()
        .await;
        let remote = Arc::new(RemoteSession {
            actor_ref: remote_ref,
            peer_label: "peer".to_string(),
            remote_node_id: node.map(str::to_owned),
            mesh: None,
            session_id: session_id.to_string(),
        });
        fixture
            .registry
            .insert(session_id.to_string(), remote.clone());
        let relay_ref = crate::EventRelayActor::spawn(crate::EventRelayActor::new(
            fixture.registry.config.event_sink.clone(),
            session_id.to_string(),
            "peer".to_string(),
            None,
            None,
        ));
        let relay_actor_id = relay_ref.id().sequence_id();
        state.attachments().relays.insert(
            session_id.to_string(),
            RemoteRelayRegistration {
                remote,
                relay_actor_id,
                relay_dht_name: format!("relay::{session_id}::{relay_actor_id}"),
                registered_relay_names: Vec::new(),
                relay_ref,
                mesh: None,
                matched_scope: None,
                unverified: false,
                outages: 0,
            },
        );
        relay_actor_id
    }

    /// A verification answered before a later connection loss does not clear
    /// the mark that loss set.
    #[tokio::test]
    async fn verification_older_than_the_last_outage_keeps_the_mark() {
        let mut fixture = RegistryFixture::new().await;
        let state = RemoteState::default();
        // Attachments are marked only for a remote session of the lost node.
        let current =
            install_test_registration(&mut fixture, &state, "remote-session", Some("owner-node"))
                .await;
        let epoch = state.attachments().outage_epoch();
        assert_eq!(
            state
                .attachments()
                .mark_unverified(&fixture.registry, Some("other-node")),
            0,
            "another node's connection loss marks nothing"
        );
        assert!(!state.attachments().relays["remote-session"].unverified);
        assert_eq!(
            state
                .attachments()
                .mark_unverified(&fixture.registry, Some("owner-node")),
            1
        );
        // The verification started from the first outage; a second one
        // happens before its answer is recorded.
        assert_eq!(
            state
                .attachments()
                .mark_unverified(&fixture.registry, Some("owner-node")),
            0,
            "already marked"
        );
        assert!(state.attachments().outage_epoch() > epoch);
        assert!(
            !state
                .attachments()
                .mark_verified("remote-session", current, 1)
        );
        assert!(state.attachments().relays["remote-session"].unverified);
        assert!(
            state
                .attachments()
                .mark_verified("remote-session", current, 2)
        );
        assert!(!state.attachments().relays["remote-session"].unverified);
        assert!(
            !state
                .attachments()
                .mark_verified("remote-session", current + 1, 2),
            "another generation is not cleared"
        );
    }

    #[tokio::test]
    async fn invalidate_remote_attachment_ignores_stale_generation() {
        let mut fixture = RegistryFixture::new().await;
        let state = RemoteState::default();
        let current = install_test_registration(&mut fixture, &state, "remote-session", None).await;

        let invalidated = state.attachments().invalidate_if_current(
            &mut fixture.registry,
            "remote-session",
            current + 1,
        );

        assert!(invalidated.is_none());
        assert_eq!(
            state.attachments().attachment_id("remote-session"),
            Some(current)
        );
    }

    #[tokio::test]
    async fn invalidate_remote_attachment_removes_matching_generation_atomically() {
        let mut fixture = RegistryFixture::new().await;
        let state = RemoteState::default();
        let current = install_test_registration(&mut fixture, &state, "remote-session", None).await;

        let invalidated = state
            .attachments()
            .invalidate_if_current(&mut fixture.registry, "remote-session", current)
            .expect("matching generation should be removed");

        assert_eq!(invalidated.attachment_id, current);
        assert!(fixture.registry.get("remote-session").is_none());
        assert!(
            state
                .attachments()
                .attachment_id("remote-session")
                .is_none()
        );
        cleanup_installed_remote_attachment(invalidated, false).await;
    }
}
