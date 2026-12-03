//! Session registry - manages session actors.
//!
//! Lives on the server layer. Not an actor — just a plain data structure
//! protected by a mutex (acceptable: only accessed for routing, not during execution).

use crate::acp::protocol::{
    Error, ListSessionsRequest, ListSessionsResponse, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigSelectOption, SessionInfo, SessionMode,
    SessionModeState,
};
use crate::agent::agent_config::AgentConfig;
use crate::agent::core::{AgentMode, SessionRuntime};
use crate::agent::remote::SessionActorRef;
#[cfg(feature = "remote")]
use crate::agent::remote::event_relay::RemoteSessionDisconnect;
#[cfg(feature = "remote")]
use crate::agent::remote::scope::{MeshScopeId, scoped_event_relay, scoped_session};
use crate::agent::session_actor::SessionActor;
use crate::error::AgentError;
use crate::profile_host::ProfileMetadata;
use kameo::actor::ActorRef;
#[cfg(feature = "remote")]
use kameo::actor::Spawn;
#[cfg(feature = "remote")]
use querymt_remote::MeshRuntimeHandle;
use std::collections::HashMap;
use std::sync::Arc;
#[cfg(feature = "remote")]
use tokio::sync::mpsc;

#[cfg(feature = "remote")]
pub(crate) fn select_relay_scope(
    active_scopes: &[MeshScopeId],
    preferred_scope: Option<MeshScopeId>,
) -> MeshScopeId {
    preferred_scope
        .filter(|scope| active_scopes.contains(scope))
        .or_else(|| active_scopes.first().cloned())
        .unwrap_or_else(MeshScopeId::lan_default)
}

pub fn all_session_modes() -> Vec<SessionMode> {
    vec![
        SessionMode::new("build", "Build").description("Full read/write mode"),
        SessionMode::new("plan", "Plan").description("Read-only planning mode"),
        SessionMode::new("review", "Review").description("Read-only review mode"),
    ]
}

pub fn mode_state(mode: AgentMode) -> SessionModeState {
    SessionModeState::new(mode.as_str(), all_session_modes())
}

/// Build the full set of session configuration options for the given mode and reasoning effort.
///
/// This is the single source of truth for config option shape — used by session creation,
/// set_session_config_option responses, and config_option_update notifications.
pub fn config_options(
    mode: AgentMode,
    reasoning_effort: Option<querymt::chat::ReasoningEffort>,
) -> Vec<SessionConfigOption> {
    config_options_with_profiles(mode, reasoning_effort, None, &[])
}

pub fn config_options_with_profiles(
    mode: AgentMode,
    reasoning_effort: Option<querymt::chat::ReasoningEffort>,
    current_profile_id: Option<&str>,
    profiles: &[ProfileMetadata],
) -> Vec<SessionConfigOption> {
    let effort_value = reasoning_effort
        .map(|e| e.to_string())
        .unwrap_or_else(|| "auto".to_string());
    let mut options = Vec::new();

    if !profiles.is_empty() {
        let profile_value = current_profile_id
            .map(str::to_string)
            .unwrap_or_else(|| profiles[0].id.clone());
        let profile_options: Vec<SessionConfigSelectOption> = profiles
            .iter()
            .map(|profile| {
                let mut option =
                    SessionConfigSelectOption::new(profile.id.clone(), profile.name.clone());
                if let Some(description) = profile.description.as_deref() {
                    option = option.description(description);
                }
                option
            })
            .collect();
        options.push(
            SessionConfigOption::select("profile", "Profile", profile_value, profile_options)
                .description("Controls the active profile for this session"),
        );
    }

    options.extend([
        SessionConfigOption::select(
            "mode",
            "Session Mode",
            mode.as_str(),
            vec![
                SessionConfigSelectOption::new("build", "Build")
                    .description("Full read/write mode"),
                SessionConfigSelectOption::new("plan", "Plan")
                    .description("Read-only planning mode"),
                SessionConfigSelectOption::new("review", "Review")
                    .description("Read-only review mode"),
            ],
        )
        .description("Controls how the agent operates for this session")
        .category(SessionConfigOptionCategory::Mode),
        SessionConfigOption::select(
            "reasoning_effort",
            "Reasoning Effort",
            effort_value,
            vec![
                SessionConfigSelectOption::new("auto", "Auto")
                    .description("Use model-specific defaults"),
                SessionConfigSelectOption::new("low", "Low")
                    .description("Minimal thinking, fastest responses"),
                SessionConfigSelectOption::new("medium", "Medium").description("Balanced thinking"),
                SessionConfigSelectOption::new("high", "High").description("Thorough thinking"),
                SessionConfigSelectOption::new("max", "Max")
                    .description("Deepest thinking, highest budget"),
            ],
        )
        .description("Controls reasoning depth for this session")
        .category(SessionConfigOptionCategory::ThoughtLevel),
    ]);

    options
}

/// The selected model's identity, independent of discovery/catalog availability.
pub(crate) fn model_config_option(
    provider: &str,
    model: &str,
    provider_node_id: Option<&str>,
) -> SessionConfigOption {
    let id = format!("{provider}/{model}");
    SessionConfigOption::select(
        "model",
        "Model",
        id.clone(),
        vec![SessionConfigSelectOption::new(id.clone(), model)],
    )
    .meta(serde_json::Map::from_iter([(
        "querymt".into(),
        serde_json::json!({ "modelEntry": {
            "id": id, "provider": provider, "model": model, "node_id": provider_node_id,
        }}),
    )]))
}

/// Register through the shared boundary so local, profile and remote sessions
/// all evict stopped actors without keeping either actor or registry alive.
pub(crate) async fn register_prepared_session(
    registry: &Arc<tokio::sync::Mutex<SessionRegistry>>,
    prepared: &crate::agent::session_materializer::PreparedSession,
) -> SessionActorRef {
    let session_ref = registry
        .lock()
        .await
        .register_prepared_session(prepared)
        .await;
    let registry = Arc::downgrade(registry);
    let actor = prepared.actor_ref.downgrade();
    let id = prepared.actor_ref.id();
    let session_id = prepared.session_id.clone();
    tokio::spawn(async move {
        actor.wait_for_shutdown().await;
        if let Some(registry) = registry.upgrade() {
            registry
                .lock()
                .await
                .remove_local_if_same_actor(&session_id, id);
        }
    });
    session_ref
}

/// Wait out graceful draining outside the registry lock before replacing an actor.
pub(crate) async fn live_session(
    registry: &tokio::sync::Mutex<SessionRegistry>,
    session_id: &str,
) -> Option<SessionActorRef> {
    loop {
        let session = registry.lock().await.get(session_id).cloned()?;
        match session {
            SessionActorRef::Local(ref actor) if !actor.is_alive() => {
                actor.wait_for_shutdown().await;
                registry
                    .lock()
                    .await
                    .remove_local_if_same_actor(session_id, actor.id());
            }
            _ => return Some(session),
        }
    }
}

/// Controls how a materialized session actor is integrated with remote infra.
pub struct SessionMaterializationOptions {
    pub attach_mesh_handle: bool,
    pub register_in_dht: bool,
}

/// Manages session actors. Lives on the server layer.
pub struct SessionMaterialization {
    pub actor_ref: ActorRef<SessionActor>,
    pub runtime: Arc<SessionRuntime>,
}

#[cfg(feature = "remote")]
#[derive(Clone)]
struct RemoteRelayRegistration {
    relay_actor_id: u64,
    relay_dht_name: String,
    registered_relay_names: Vec<String>,
    relay_ref: ActorRef<crate::agent::remote::EventRelayActor>,
    linked: bool,
    mesh: Option<crate::agent::remote::MeshHandle>,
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
#[cfg(feature = "remote")]
#[derive(Clone)]
#[doc(hidden)]
pub struct RemoteAttachmentSnapshot {
    pub session_ref: SessionActorRef,
    pub attachment_id: u64,
    pub remote_actor_id: u64,
    pub node_id: Option<String>,
    pub peer_label: String,
    pub matched_scope: Option<MeshScopeId>,
    /// The connection to the owner was lost since the attachment was last
    /// verified; it is checked before its next use.
    pub unverified: bool,
    /// Connection losses recorded for this attachment; passed back to
    /// [`SessionRegistry::mark_remote_attachment_verified`].
    pub outages: u64,
    /// Peer-scoped name of the attachment's event relay, as the owner holds it.
    pub relay_dht_name: String,
}

/// Fully prepared control + relay attachment which has not yet been published
/// in the registry. Preparation performs all remote work before commit.
#[cfg(feature = "remote")]
pub(crate) struct PreparedRemoteAttachment {
    armed: bool,
    session_id: String,
    session_ref: SessionActorRef,
    relay_actor_id: u64,
    relay_dht_name: String,
    registered_relay_names: Vec<String>,
    relay_ref: ActorRef<crate::agent::remote::EventRelayActor>,
    linked: bool,
    mesh: Option<crate::agent::remote::MeshHandle>,
    matched_scope: Option<MeshScopeId>,
    /// The registry's connection-loss count when preparation began. A loss
    /// recorded since then may have ended this candidate's owner connection
    /// after its health check, so it is installed unverified.
    observed_outage_epoch: Option<u64>,
}

#[cfg(feature = "remote")]
impl PreparedRemoteAttachment {
    /// Record the registry's [`SessionRegistry::outage_epoch`] read before
    /// the candidate's owner was first contacted.
    pub(crate) fn observe_outages(&mut self, epoch: u64) {
        self.observed_outage_epoch = Some(epoch);
    }
}

/// Complete installed attachment returned when registry ownership is removed.
/// Cleanup is deliberately asynchronous and must happen after releasing the
/// registry lock.
#[cfg(feature = "remote")]
pub(crate) struct InstalledRemoteAttachment {
    pub(crate) session_id: String,
    pub(crate) session_ref: SessionActorRef,
    pub(crate) attachment_id: u64,
    pub(crate) remote_actor_id: u64,
    relay_dht_name: String,
    registered_relay_names: Vec<String>,
    relay_ref: ActorRef<crate::agent::remote::EventRelayActor>,
    linked: bool,
    mesh: Option<crate::agent::remote::MeshHandle>,
    matched_scope: Option<MeshScopeId>,
}

#[cfg(feature = "remote")]
#[derive(Debug)]
pub(crate) struct RemoteAttachmentInstallConflict {
    pub(crate) expected_attachment_id: Option<u64>,
    pub(crate) current_attachment_id: Option<u64>,
}

#[cfg(feature = "remote")]
#[derive(Clone)]
pub(crate) struct RemoteAttachmentPrepareContext {
    pub(crate) event_sink: Arc<querymt_agent_services::event_sink::EventSink>,
    pub(crate) disconnect_tx: Option<mpsc::UnboundedSender<RemoteSessionDisconnect>>,
}

#[cfg(feature = "remote")]
#[derive(Default)]
pub(crate) struct SessionExports {
    mesh: Option<crate::agent::remote::MeshHandle>,
    actors: HashMap<String, LocalSessionExport>,
}

#[cfg(feature = "remote")]
struct LocalSessionExport {
    actor: kameo::actor::WeakActorRef<SessionActor>,
    routed: bool,
    scopes: std::collections::HashSet<MeshScopeId>,
}

#[cfg(feature = "remote")]
impl LocalSessionExport {
    fn publish(
        &mut self,
        mesh: &crate::agent::remote::MeshHandle,
        id: &str,
        scopes: &[MeshScopeId],
    ) -> Vec<tokio::task::JoinHandle<()>> {
        let Some(actor) = self.actor.upgrade().filter(|actor| actor.is_alive()) else {
            return Vec::new();
        };
        if !self.routed {
            crate::agent::remote::remote_actor_impl::register_session_routes(mesh, &actor, id);
            self.routed = true;
        }
        scopes
            .iter()
            .filter_map(|scope| {
                let name = scoped_session(scope, id);
                // Leaving a scope can remove its callbacks without changing the export runtime.
                (self.scopes.insert(scope.clone()) || !mesh.has_re_register_fn(&name))
                    .then(|| mesh.start_register_actor(actor.clone(), name))
            })
            .collect()
    }

    fn withdraw(&mut self, mesh: &crate::agent::remote::MeshHandle, id: &str) {
        if self.routed
            && let Some(router) = mesh.inbound_router()
        {
            router.withdraw_actor(self.actor.id());
        }
        self.routed = false;
        for scope in self.scopes.drain() {
            mesh.deregister_actor(&scoped_session(&scope, id));
        }
    }
}

#[cfg(feature = "remote")]
impl SessionExports {
    pub(crate) fn set_mesh(&mut self, mesh: Option<crate::agent::remote::MeshHandle>) {
        if let Some(old) = &self.mesh
            && mesh
                .as_ref()
                .is_none_or(|new| !old.same_export_runtime(new))
        {
            for (id, export) in &mut self.actors {
                export.withdraw(old, id);
            }
        }
        self.mesh = mesh;
        if let Some(mesh) = &self.mesh {
            let scopes = MeshRuntimeHandle::from(mesh.clone()).active_scopes();
            for (id, export) in &mut self.actors {
                export.publish(mesh, id, &scopes);
            }
        }
    }

    pub(crate) fn publish_scope(
        &mut self,
        runtime: &MeshRuntimeHandle,
        scope: &MeshScopeId,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        let Some(mesh) = self
            .mesh
            .as_ref()
            .filter(|mesh| mesh.same_export_runtime(runtime.as_mesh_handle()))
        else {
            return Vec::new();
        };
        self.actors
            .iter_mut()
            .flat_map(|(id, export)| export.publish(mesh, id, std::slice::from_ref(scope)))
            .collect()
    }

    fn insert(&mut self, id: &str, actor: &ActorRef<SessionActor>) {
        if self
            .actors
            .get(id)
            .is_some_and(|export| export.actor.id() == actor.id())
        {
            return;
        }
        self.remove(id);
        let mut export = LocalSessionExport {
            actor: actor.downgrade(),
            routed: false,
            scopes: Default::default(),
        };
        if let Some(mesh) = &self.mesh {
            let scopes = MeshRuntimeHandle::from(mesh.clone()).active_scopes();
            export.publish(mesh, id, &scopes);
        }
        self.actors.insert(id.to_owned(), export);
    }

    fn remove(&mut self, id: &str) {
        if let Some(mut export) = self.actors.remove(id)
            && let Some(mesh) = &self.mesh
        {
            export.withdraw(mesh, id);
        }
    }
}

pub struct SessionRegistry {
    pub config: Arc<AgentConfig>,
    sessions: HashMap<String, SessionActorRef>,
    local_actor_refs: HashMap<String, ActorRef<SessionActor>>,
    /// Tracks the per-session relay actor so attach/detach can manage
    /// event forwarding and remote actor links together.
    #[cfg(feature = "remote")]
    relay_actor_ids: HashMap<String, RemoteRelayRegistration>,
    // Export ownership is synchronous; it never holds a lock over DHT I/O.
    #[cfg(feature = "remote")]
    pub(crate) exports: Arc<parking_lot::Mutex<SessionExports>>,
    #[cfg(feature = "remote")]
    remote_disconnect_tx: Option<mpsc::UnboundedSender<RemoteSessionDisconnect>>,
    /// Counts recorded owner connection losses, whether or not an installed
    /// attachment was affected, so a candidate still being prepared notices.
    #[cfg(feature = "remote")]
    outage_epoch: u64,
}

impl SessionRegistry {
    pub fn new(config: Arc<AgentConfig>) -> Self {
        Self {
            config,
            sessions: HashMap::new(),
            local_actor_refs: HashMap::new(),
            #[cfg(feature = "remote")]
            relay_actor_ids: HashMap::new(),
            #[cfg(feature = "remote")]
            exports: Default::default(),
            #[cfg(feature = "remote")]
            remote_disconnect_tx: None,
            #[cfg(feature = "remote")]
            outage_epoch: 0,
        }
    }

    /// The number of owner connection losses recorded so far.
    #[cfg(feature = "remote")]
    pub(crate) fn outage_epoch(&self) -> u64 {
        self.outage_epoch
    }

    #[cfg(feature = "remote")]
    pub(crate) fn set_remote_disconnect_tx(
        &mut self,
        tx: mpsc::UnboundedSender<RemoteSessionDisconnect>,
    ) {
        self.remote_disconnect_tx = Some(tx);
    }

    #[cfg(feature = "remote")]
    pub(crate) fn remote_attachment_prepare_context(&self) -> RemoteAttachmentPrepareContext {
        RemoteAttachmentPrepareContext {
            event_sink: self.config.event_sink.clone(),
            disconnect_tx: self.remote_disconnect_tx.clone(),
        }
    }

    /// Set the mesh handle so that `remove()` and `detach_remote_session()`
    /// can deregister actors from the re-registration map.
    ///
    /// When a mesh handle is provided, all existing **local** sessions in the
    /// registry are registered in the DHT so that remote peers can discover
    /// and attach to them.
    #[cfg(feature = "remote")]
    pub fn set_mesh(&mut self, mesh: Option<crate::agent::remote::MeshHandle>) {
        self.exports.lock().set_mesh(mesh);
    }

    /// Get a reference to the session actor for routing.
    pub fn get(&self, session_id: &str) -> Option<&SessionActorRef> {
        self.sessions.get(session_id)
    }

    /// Clone actor refs for loaded sessions without awaiting while the registry is locked.
    pub(crate) fn get_many<'a>(
        &self,
        session_ids: impl IntoIterator<Item = &'a str>,
    ) -> HashMap<String, SessionActorRef> {
        session_ids
            .into_iter()
            .filter_map(|id| {
                self.sessions
                    .get(id)
                    .cloned()
                    .map(|actor| (id.to_string(), actor))
            })
            .collect()
    }

    /// Insert a pre-spawned session actor into the registry.
    ///
    /// Accepts anything that converts into a `SessionActorRef`, including
    /// a bare `ActorRef<SessionActor>` (via the `From` impl).
    pub fn insert(&mut self, session_id: String, actor_ref: impl Into<SessionActorRef>) {
        self.remove(&session_id);
        self.sessions.insert(session_id, actor_ref.into());
    }

    /// Register a prepared session actor into the registry (fast, map-only operation).
    ///
    /// This is the "Register" phase of the 3-phase materialization pattern.
    /// It performs ONLY in-memory HashMap operations and should complete in microseconds.
    ///
    /// This does NOT:
    /// - Query the database
    /// - Initialize MCP servers
    /// - Spawn actors (already done in Prepare phase)
    /// - Register with DHT (done in Finalize phase)
    /// - Emit events (done in Finalize phase)
    /// - Set bridge (done in Finalize phase to avoid holding lock during await)
    ///
    /// # Arguments
    ///
    /// * `prepared` - The prepared session from `SessionMaterializer::prepare_*()` methods
    ///
    /// # Returns
    ///
    /// The `SessionActorRef` for routing to the session actor.
    pub async fn register_prepared_session(
        &mut self,
        prepared: &crate::agent::session_materializer::PreparedSession,
    ) -> SessionActorRef {
        let session_ref = SessionActorRef::from(prepared.actor_ref.clone());
        #[cfg(feature = "remote")]
        {
            let mut exports = self.exports.lock();
            if prepared.register_in_dht {
                exports.insert(&prepared.session_id, &prepared.actor_ref);
            } else {
                exports.remove(&prepared.session_id);
            }
        }
        self.sessions
            .insert(prepared.session_id.clone(), session_ref.clone());
        self.local_actor_refs
            .insert(prepared.session_id.clone(), prepared.actor_ref.clone());

        session_ref
    }

    pub fn local_actor_ref(&self, session_id: &str) -> Option<&ActorRef<SessionActor>> {
        self.local_actor_refs.get(session_id)
    }

    pub(crate) fn remove_local_if_same_actor(
        &mut self,
        session_id: &str,
        id: kameo::actor::ActorId,
    ) -> bool {
        let same = matches!(
            self.sessions.get(session_id),
            Some(SessionActorRef::Local(actor)) if actor.id() == id
        );
        if same {
            self.remove(session_id);
        }
        same
    }

    /// Remove a session actor from the registry.
    ///
    /// Also deregisters the session's re-registration closure from the mesh
    /// (if available) so dead actors don't accumulate (Phase 4 of Bug 1 fix).
    pub fn remove(&mut self, session_id: &str) -> Option<SessionActorRef> {
        #[cfg(feature = "remote")]
        self.exports.lock().remove(session_id);
        self.local_actor_refs.remove(session_id);
        self.sessions.remove(session_id)
    }

    /// List all session IDs in the registry.
    pub fn session_ids(&self) -> Vec<String> {
        self.sessions.keys().cloned().collect()
    }

    /// Number of active sessions.
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// Return `(session_id, peer_label, remote_node_id)` tuples for all remote sessions.
    ///
    /// Used by the UI session-list handler to include remote sessions in the
    /// session picker alongside local (persisted) sessions.
    #[cfg(feature = "remote")]
    pub fn remote_sessions(&self) -> Vec<(String, String, Option<String>)> {
        self.sessions
            .iter()
            .filter_map(|(id, r)| match r {
                SessionActorRef::Remote(remote) => Some((
                    id.clone(),
                    remote.peer_label.clone(),
                    remote.remote_node_id.clone(),
                )),
                SessionActorRef::Local(_) => None,
            })
            .collect()
    }

    /// Attachment generation (relay actor id) of the currently installed
    /// remote attachment, if any. Used by the connection coordinator for
    /// generation-aware invalidation (plan §2/§3).
    #[cfg(feature = "remote")]
    pub fn remote_attachment_id(&self, session_id: &str) -> Option<u64> {
        self.relay_actor_ids
            .get(session_id)
            .map(|registration| registration.relay_actor_id)
    }

    /// Snapshot the complete routing identity of the current attachment.
    #[cfg(feature = "remote")]
    #[doc(hidden)]
    pub fn remote_attachment(&self, session_id: &str) -> Option<RemoteAttachmentSnapshot> {
        let session_ref = self.sessions.get(session_id)?.clone();
        let registration = self.relay_actor_ids.get(session_id)?;
        let SessionActorRef::Remote(remote) = &session_ref else {
            return None;
        };
        let remote_actor_id = remote.actor_ref.id().sequence_id();
        let node_id = remote.remote_node_id.clone();
        let peer_label = remote.peer_label.clone();
        Some(RemoteAttachmentSnapshot {
            session_ref,
            attachment_id: registration.relay_actor_id,
            remote_actor_id,
            node_id,
            peer_label,
            matched_scope: registration.matched_scope.clone(),
            unverified: registration.unverified,
            outages: registration.outages,
            relay_dht_name: registration.relay_dht_name.clone(),
        })
    }

    /// Mark the attachments whose owner is `node_id` as unverified. Returns
    /// how many were marked.
    #[cfg(feature = "remote")]
    pub(crate) fn mark_remote_attachments_unverified(&mut self, node_id: Option<&str>) -> usize {
        self.outage_epoch += 1;
        let mut marked = 0;
        for (session_id, registration) in self.relay_actor_ids.iter_mut() {
            let Some(SessionActorRef::Remote(remote)) = self.sessions.get(session_id) else {
                continue;
            };
            if node_id.is_some_and(|node| remote.remote_node_id.as_deref() != Some(node)) {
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
    #[cfg(feature = "remote")]
    pub(crate) fn mark_remote_attachment_verified(
        &mut self,
        session_id: &str,
        attachment_id: u64,
        outages: u64,
    ) -> bool {
        if let Some(registration) = self.relay_actor_ids.get_mut(session_id)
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
    #[cfg(feature = "remote")]
    pub(crate) fn install_remote_attachment(
        &mut self,
        mut prepared: PreparedRemoteAttachment,
        expected_attachment_id: Option<u64>,
    ) -> Result<
        Option<InstalledRemoteAttachment>,
        Box<(PreparedRemoteAttachment, RemoteAttachmentInstallConflict)>,
    > {
        let current_attachment_id = self.remote_attachment_id(&prepared.session_id);
        if current_attachment_id != expected_attachment_id
            || self
                .sessions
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
        let old = self.take_remote_attachment_if_current(&session_id, expected_attachment_id);
        self.sessions
            .insert(session_id.clone(), prepared.session_ref.clone());
        self.local_actor_refs.remove(&session_id);
        self.relay_actor_ids.insert(
            session_id,
            RemoteRelayRegistration {
                relay_actor_id: prepared.relay_actor_id,
                relay_dht_name: prepared.relay_dht_name.clone(),
                registered_relay_names: prepared.registered_relay_names.clone(),
                relay_ref: prepared.relay_ref.clone(),
                linked: prepared.linked,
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
    #[cfg(feature = "remote")]
    pub(crate) fn invalidate_remote_attachment_if_current(
        &mut self,
        session_id: &str,
        attachment_id: u64,
    ) -> Option<InstalledRemoteAttachment> {
        self.take_remote_attachment_if_current(session_id, Some(attachment_id))
    }

    /// Remove the current remote attachment from registry ownership.
    #[cfg(feature = "remote")]
    pub(crate) fn take_remote_attachment(
        &mut self,
        session_id: &str,
    ) -> Option<InstalledRemoteAttachment> {
        let attachment_id = self.remote_attachment_id(session_id)?;
        self.take_remote_attachment_if_current(session_id, Some(attachment_id))
    }

    #[cfg(feature = "remote")]
    fn take_remote_attachment_if_current(
        &mut self,
        session_id: &str,
        expected_attachment_id: Option<u64>,
    ) -> Option<InstalledRemoteAttachment> {
        if self.remote_attachment_id(session_id) != expected_attachment_id {
            return None;
        }
        let session_ref = self.sessions.get(session_id)?.clone();
        let registration = self.relay_actor_ids.remove(session_id)?;
        self.sessions.remove(session_id);
        self.local_actor_refs.remove(session_id);
        let remote_actor_id = match &session_ref {
            SessionActorRef::Remote(remote) => remote.actor_ref.id().sequence_id(),
            SessionActorRef::Local(_) => 0,
        };
        Some(InstalledRemoteAttachment {
            session_id: session_id.to_string(),
            session_ref,
            attachment_id: registration.relay_actor_id,
            remote_actor_id,
            relay_dht_name: registration.relay_dht_name,
            registered_relay_names: registration.registered_relay_names,
            relay_ref: registration.relay_ref,
            linked: registration.linked,
            mesh: registration.mesh,
            matched_scope: registration.matched_scope,
        })
    }
    /// List all sessions (queries the store, not the actors).
    pub async fn list_sessions(
        &self,
        req: ListSessionsRequest,
    ) -> Result<ListSessionsResponse, Error> {
        let sessions = self
            .config
            .provider
            .history_store()
            .list_sessions()
            .await
            .map_err(|e| Error::internal_error().data(e.to_string()))?;

        let session_infos: Vec<SessionInfo> = sessions
            .into_iter()
            .map(|s| {
                let mut info = SessionInfo::new(
                    crate::acp::protocol::SessionId::from(s.public_id),
                    std::path::PathBuf::new(),
                );
                if let Some(name) = s.name {
                    info.title = Some(name);
                }
                if let Some(updated_at) = s.updated_at {
                    info.updated_at = Some(
                        updated_at
                            .format(&time::format_description::well_known::Rfc3339)
                            .unwrap_or_default(),
                    );
                }
                info
            })
            .collect();

        let filtered_infos = if let Some(_cwd) = req.cwd {
            // TODO: Filter by cwd once we store cwd per session
            session_infos
        } else {
            session_infos
        };

        let start_idx = req
            .cursor
            .as_ref()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);
        let limit = 100;
        let end_idx = (start_idx + limit).min(filtered_infos.len());
        let paginated = filtered_infos[start_idx..end_idx].to_vec();
        let next_cursor = if end_idx < filtered_infos.len() {
            Some(end_idx.to_string())
        } else {
            None
        };

        Ok(ListSessionsResponse::new(paginated).next_cursor(next_cursor))
    }
}

#[cfg(feature = "remote")]
impl PreparedRemoteAttachment {
    pub(crate) fn session_ref(&self) -> &SessionActorRef {
        &self.session_ref
    }

    pub(crate) fn attachment_id(&self) -> u64 {
        self.relay_actor_id
    }
}

#[cfg(feature = "remote")]
impl Drop for PreparedRemoteAttachment {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(mesh) = &self.mesh {
            if let Some(router) = mesh.inbound_router() {
                router.withdraw_actor(self.relay_ref.id());
            }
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
#[cfg(feature = "remote")]
pub(crate) async fn prepare_remote_attachment(
    context: RemoteAttachmentPrepareContext,
    session_id: String,
    remote_ref: kameo::actor::RemoteActorRef<SessionActor>,
    peer_label: String,
    mesh: Option<crate::agent::remote::MeshHandle>,
    preferred_scope: Option<MeshScopeId>,
    remote_node_id: Option<String>,
) -> Result<PreparedRemoteAttachment, AgentError> {
    use crate::agent::remote::EventRelayActor;

    let session_ref = SessionActorRef::Remote(crate::agent::remote::RemoteSession {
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
        .with_gap_source(session_ref.clone()),
    );
    let relay_actor_id = relay_ref.id().sequence_id();
    let mut candidate = PreparedRemoteAttachment {
        armed: true,
        session_id,
        session_ref,
        relay_actor_id,
        relay_dht_name: String::new(),
        registered_relay_names: Vec::new(),
        relay_ref,
        linked: false,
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

    if let Some(router) = candidate
        .mesh
        .as_ref()
        .and_then(|mesh| mesh.inbound_router())
    {
        let owner = remote_ref
            .id()
            .peer_id()
            .copied()
            .ok_or(AgentError::MeshAccessDenied)?;
        crate::agent::remote::remote_actor_impl::register_session_relay(
            router,
            &candidate.relay_ref,
            owner,
            &candidate.session_id,
        );
    }
    let relay_remote_ref = candidate.relay_ref.into_remote_ref().await;
    if let Err(error) = candidate
        .session_ref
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
        let denied = AgentError::is_acp_mesh_access_denied(&error);
        cleanup_attachment_parts(candidate.cleanup_parts(), !unavailable && !denied).await;
        candidate.armed = false;
        if denied {
            return Err(AgentError::MeshAccessDenied);
        }
        return Err(AgentError::RemoteActor(format!(
            "failed to subscribe remote session events: {error}"
        )));
    }

    // Guarded subscriptions use peer-bound RPCs, not Kameo lifecycle authority.
    // Legacy runtimes still use links to track attachment liveness.
    if candidate
        .mesh
        .as_ref()
        .is_none_or(|mesh| mesh.inbound_router().is_none())
    {
        match candidate.relay_ref.link_remote(&remote_ref).await {
            Ok(()) => candidate.linked = true,
            // The guarded ingress refuses generic links even after accepting
            // a peer-bound subscription. The coordinator checks that same
            // session's liveness before installing the attachment.
            Err(kameo::error::RemoteSendError::BadActorType) => {
                // Kameo inserts the local link before asking the owner.
                // Unlink removes it locally even if the owner also refuses Unlink.
                let _ = candidate.relay_ref.unlink_remote(&remote_ref).await;
            }
            Err(error) => {
                abort_prepared_remote_attachment(candidate).await;
                return Err(AgentError::RemoteActor(format!(
                    "failed to link event relay to remote session: {error}"
                )));
            }
        }
    }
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
#[cfg(feature = "remote")]
pub(crate) async fn abort_prepared_remote_attachment(mut candidate: PreparedRemoteAttachment) {
    cleanup_attachment_parts(candidate.cleanup_parts(), true).await;
    candidate.armed = false;
}

/// Clean up a removed/replaced attachment without touching registry state or
/// durable bookmark identity.
#[cfg(feature = "remote")]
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
#[cfg(feature = "remote")]
struct RemoteAttachmentCleanupParts<'a> {
    session_id: &'a str,
    session_ref: &'a SessionActorRef,
    attachment_id: u64,
    relay_dht_name: &'a str,
    registered_relay_names: &'a [String],
    relay_ref: &'a ActorRef<crate::agent::remote::EventRelayActor>,
    linked: bool,
    mesh: Option<&'a crate::agent::remote::MeshHandle>,
}

#[cfg(feature = "remote")]
impl PreparedRemoteAttachment {
    fn cleanup_parts(&self) -> RemoteAttachmentCleanupParts<'_> {
        RemoteAttachmentCleanupParts {
            session_id: &self.session_id,
            session_ref: &self.session_ref,
            attachment_id: self.relay_actor_id,
            relay_dht_name: &self.relay_dht_name,
            registered_relay_names: &self.registered_relay_names,
            relay_ref: &self.relay_ref,
            linked: self.linked,
            mesh: self.mesh.as_ref(),
        }
    }
}

#[cfg(feature = "remote")]
impl InstalledRemoteAttachment {
    fn cleanup_parts(&self) -> RemoteAttachmentCleanupParts<'_> {
        RemoteAttachmentCleanupParts {
            session_id: &self.session_id,
            session_ref: &self.session_ref,
            attachment_id: self.attachment_id,
            relay_dht_name: &self.relay_dht_name,
            registered_relay_names: &self.registered_relay_names,
            relay_ref: &self.relay_ref,
            linked: self.linked,
            mesh: self.mesh.as_ref(),
        }
    }
}

#[cfg(feature = "remote")]
async fn cleanup_attachment_parts(parts: RemoteAttachmentCleanupParts<'_>, notify_remote: bool) {
    let RemoteAttachmentCleanupParts {
        session_id,
        session_ref,
        attachment_id,
        relay_dht_name,
        registered_relay_names,
        relay_ref,
        linked,
        mesh,
    } = parts;
    if notify_remote {
        let mut may_unsubscribe = true;
        if linked
            && let SessionActorRef::Remote(remote) = session_ref
            && let Err(error) = relay_ref.unlink_remote(&remote.actor_ref).await
        {
            // Keep the owner's observer marker until the still-linked relay
            // dies; unsubscribing now would misclassify it as an unrelated failure.
            may_unsubscribe = false;
            log::warn!(
                "remote attachment cleanup: unlink failed for {} (attachment_id={}): {}",
                session_id,
                attachment_id,
                error
            );
        }
        if may_unsubscribe
            && let Err(error) = session_ref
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
    }

    if let Some(mesh) = mesh {
        if let Some(router) = mesh.inbound_router() {
            router.withdraw_actor(relay_ref.id());
        }
        let runtime = MeshRuntimeHandle::from(mesh.clone());
        for name in registered_relay_names {
            runtime.deregister_actor(name);
        }
    }
    relay_ref.kill();
    let (remote_actor_id, node_id, peer_label) = match session_ref {
        SessionActorRef::Remote(remote) => (
            remote.actor_ref.id().sequence_id(),
            remote.remote_node_id.as_deref().unwrap_or(""),
            remote.peer_label.as_str(),
        ),
        SessionActorRef::Local(_) => (0, "", ""),
    };
    log::info!(
        "remote attachment cleanup complete for {} (attachment_id={}, remote_actor_id={}, node_id={}, peer_label={})",
        session_id,
        attachment_id,
        remote_actor_id,
        node_id,
        peer_label,
    );
}

// ══════════════════════════════════════════════════════════════════════════
//  Tests
// ══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::agent_config_builder::AgentConfigBuilder;
    use crate::agent::core::ToolPolicy;
    use crate::agent::session_actor::SessionActor;
    use crate::test_utils::{
        MockLlmProvider, MockSessionStore, SharedLlmProvider, TestProviderFactory, mock_llm_config,
        mock_plugin_registry, mock_session,
    };
    use kameo::actor::Spawn;
    use querymt::LLMParams;
    use std::collections::HashMap;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    // ── Fixture ──────────────────────────────────────────────────────────────

    struct RegistryFixture {
        registry: SessionRegistry,
        _temp_dir: tempfile::TempDir,
    }

    impl RegistryFixture {
        async fn new() -> Self {
            let provider = Arc::new(Mutex::new(MockLlmProvider::new()));
            let shared = SharedLlmProvider {
                inner: provider.clone(),
                tools: vec![].into_boxed_slice(),
            };
            let factory = Arc::new(TestProviderFactory::new(shared));
            let (plugin_registry, temp_dir) =
                mock_plugin_registry(factory).expect("plugin registry");

            let mut store = MockSessionStore::new();
            let llm_config = mock_llm_config();
            let session = mock_session("test-session");
            store
                .expect_get_session()
                .returning(move |_| Ok(Some(session.clone())))
                .times(0..);
            store
                .expect_get_session_llm_config()
                .returning(move |_| Ok(Some(llm_config.clone())))
                .times(0..);
            store
                .expect_list_sessions()
                .returning(|| Ok(vec![]))
                .times(0..);

            let storage = Arc::new(
                crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                    .await
                    .expect("create event store"),
            );

            let config = Arc::new(
                AgentConfigBuilder::new(
                    Arc::new(plugin_registry),
                    storage,
                    LLMParams::new().provider("mock").model("mock-model"),
                )
                .with_tool_policy(ToolPolicy::ProviderOnly)
                .build(),
            );

            Self {
                registry: SessionRegistry::new(config),
                _temp_dir: temp_dir,
            }
        }

        fn spawn_actor(&self) -> kameo::actor::ActorRef<SessionActor> {
            let runtime = crate::agent::core::SessionRuntime::new(
                None,
                HashMap::new(),
                crate::agent::core::McpToolState::empty(),
            );
            let actor = SessionActor::new(
                self.registry.config.clone(),
                "test-session".to_string(),
                runtime,
            );
            SessionActor::spawn(actor)
        }
    }

    // ── Unit tests ───────────────────────────────────────────────────────────

    #[cfg(feature = "remote")]
    #[tokio::test]
    async fn registry_withdraws_current_names_and_late_finalization_cannot_republish() {
        let f = RegistryFixture::new().await;
        let handle = crate::agent::LocalAgentHandle::from_config(f.registry.config.clone());
        let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
        let runtime = MeshRuntimeHandle::from(mesh.clone());
        let prepared = handle
            .session_materializer
            .prepare_new_session(crate::acp::protocol::NewSessionRequest::new(
                std::path::PathBuf::new(),
            ))
            .await
            .unwrap();
        let id = &prepared.session_id;
        let name = scoped_session(&MeshScopeId::lan_default(), id);
        let scope = MeshScopeId::Iroh {
            mesh_id: "registry-export-fixture".into(),
        };
        let extra = scoped_session(&scope, id);
        handle.set_mesh(mesh.clone());
        register_prepared_session(&handle.registry, &prepared).await;
        assert!(mesh.has_re_register_fn(&name));
        let mut registry = handle.registry.lock().await;
        registry.exports.lock().publish_scope(&runtime, &scope);
        assert!(mesh.has_re_register_fn(&extra));
        handle.clear_mesh(); // Works even while the registry is contended.
        assert!(!mesh.has_re_register_fn(&name));
        assert!(!mesh.has_re_register_fn(&extra));
        handle.set_mesh(mesh.clone());
        assert!(mesh.has_re_register_fn(&name));
        assert!(registry.remove_local_if_same_actor(id, prepared.actor_ref.id()));
        registry.exports.lock().publish_scope(&runtime, &scope);
        drop(registry);
        handle
            .session_materializer
            .finalize_session(&prepared)
            .await
            .unwrap();
        assert!(!mesh.has_re_register_fn(&name));
        assert!(!mesh.has_re_register_fn(&extra));
    }

    #[cfg(feature = "remote")]
    #[tokio::test]
    async fn registry_republishes_existing_session_after_scope_rejoin() {
        let f = RegistryFixture::new().await;
        let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
        let runtime = MeshRuntimeHandle::from(mesh.clone());
        let mesh_id = "registry-rejoin-fixture";
        let scope = MeshScopeId::Iroh {
            mesh_id: mesh_id.into(),
        };
        let state = mesh.mesh_state_store().unwrap();
        state
            .write()
            .upsert_hosted_mesh(mesh_id.into(), None, None)
            .unwrap();

        let actor = f.spawn_actor();
        let id = "registry-rejoin-session";
        let name = scoped_session(&scope, id);
        let mut exports = f.registry.exports.lock();
        exports.set_mesh(Some(mesh.clone()));
        exports.insert(id, &actor);
        assert!(mesh.has_re_register_fn(&name));
        assert!(mesh.leave_iroh_scope(mesh_id).unwrap());
        assert!(!mesh.has_re_register_fn(&name));

        mesh.join_iroh_scope(mesh_id, Vec::new());
        assert!(mesh.active_scopes().contains(&scope));
        assert_eq!(exports.publish_scope(&runtime, &scope).len(), 1);
        assert!(mesh.has_re_register_fn(&name));
        assert!(exports.publish_scope(&runtime, &scope).is_empty());
        assert!(mesh.leave_iroh_scope(mesh_id).unwrap());
        exports.remove(id);
    }

    #[tokio::test]
    async fn stopped_actor_cleanup_does_not_evict_replacement() {
        let mut f = RegistryFixture::new().await;
        let old = f.spawn_actor();
        let fresh = f.spawn_actor();
        f.registry
            .sessions
            .insert("test-session".into(), fresh.clone().into());
        f.registry
            .local_actor_refs
            .insert("test-session".into(), fresh.clone());
        assert!(
            !f.registry
                .remove_local_if_same_actor("test-session", old.id())
        );
        assert_eq!(
            f.registry.local_actor_ref("test-session").unwrap().id(),
            fresh.id()
        );
        assert!(
            f.registry
                .remove_local_if_same_actor("test-session", fresh.id())
        );
        old.kill();
        fresh.kill();
    }

    #[tokio::test]
    async fn stopped_actor_inserted_without_side_index_is_removed() {
        let mut f = RegistryFixture::new().await;
        let actor = f.spawn_actor();
        f.registry.insert("test-session".into(), actor.clone());
        assert!(f.registry.local_actor_ref("test-session").is_none());
        actor.kill();
        actor.wait_for_shutdown().await;
        let registry = Mutex::new(f.registry);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            live_session(&registry, "test-session"),
        )
        .await
        .expect("stopped actor cleanup must terminate");
        assert!(result.is_none());
        assert!(registry.lock().await.is_empty());
    }

    #[tokio::test]
    async fn unindexed_actor_cleanup_does_not_evict_replacement() {
        let mut f = RegistryFixture::new().await;
        let old = f.spawn_actor();
        let fresh = f.spawn_actor();
        f.registry.insert("test-session".into(), fresh.clone());
        assert!(
            !f.registry
                .remove_local_if_same_actor("test-session", old.id())
        );
        assert!(
            matches!(f.registry.get("test-session"), Some(SessionActorRef::Local(actor)) if actor.id() == fresh.id())
        );
        assert!(
            f.registry
                .remove_local_if_same_actor("test-session", fresh.id())
        );
        assert!(f.registry.is_empty());
        old.kill();
        fresh.kill();
    }

    #[tokio::test]
    async fn test_new_registry_is_empty() {
        let f = RegistryFixture::new().await;
        assert!(f.registry.is_empty());
        assert_eq!(f.registry.len(), 0);
        assert!(f.registry.session_ids().is_empty());
    }

    #[test]
    fn test_mode_state_contains_all_supported_modes() {
        let state = mode_state(AgentMode::Build);
        assert_eq!(state.current_mode_id.0.as_ref(), "build");
        assert_eq!(state.available_modes.len(), 3);
    }

    #[test]
    fn test_config_options_include_mode_selector() {
        let options = config_options(AgentMode::Review, None);
        assert_eq!(options.len(), 2);
        assert_eq!(options[0].id.0.as_ref(), "mode");

        let select = match &options[0].kind {
            crate::acp::protocol::SessionConfigKind::Select(select) => select,
            _ => panic!("expected select mode option"),
        };
        assert_eq!(select.current_value.0.as_ref(), "review");

        // Verify reasoning effort option is present
        assert_eq!(options[1].id.0.as_ref(), "reasoning_effort");
        assert_eq!(
            options[1].category,
            Some(SessionConfigOptionCategory::ThoughtLevel)
        );
    }

    #[tokio::test]
    async fn test_get_nonexistent_session_returns_none() {
        let f = RegistryFixture::new().await;
        assert!(f.registry.get("no-such-session").is_none());
    }

    #[tokio::test]
    async fn test_insert_and_get_session() {
        let mut f = RegistryFixture::new().await;
        let actor_ref = f.spawn_actor();
        f.registry.insert("sess-1".to_string(), actor_ref);

        assert!(!f.registry.is_empty());
        assert_eq!(f.registry.len(), 1);
        assert!(f.registry.get("sess-1").is_some());
        assert!(f.registry.get("sess-2").is_none());
    }

    #[tokio::test]
    async fn test_insert_multiple_sessions() {
        let mut f = RegistryFixture::new().await;
        for i in 0..5 {
            let actor_ref = f.spawn_actor();
            f.registry.insert(format!("sess-{i}"), actor_ref);
        }
        assert_eq!(f.registry.len(), 5);
        let ids = f.registry.session_ids();
        assert_eq!(ids.len(), 5);
        for i in 0..5 {
            assert!(ids.contains(&format!("sess-{i}")));
        }
    }

    #[tokio::test]
    async fn test_remove_existing_session() {
        let mut f = RegistryFixture::new().await;
        let actor_ref = f.spawn_actor();
        f.registry.insert("sess-1".to_string(), actor_ref);
        assert_eq!(f.registry.len(), 1);

        let removed = f.registry.remove("sess-1");
        assert!(removed.is_some());
        assert!(f.registry.is_empty());
    }

    #[tokio::test]
    async fn test_remove_nonexistent_session_returns_none() {
        let mut f = RegistryFixture::new().await;
        let removed = f.registry.remove("no-such-session");
        assert!(removed.is_none());
        assert!(f.registry.is_empty());
    }

    #[tokio::test]
    async fn test_overwrite_existing_session_id() {
        let mut f = RegistryFixture::new().await;
        let a1 = f.spawn_actor();
        let a2 = f.spawn_actor();
        f.registry.insert("sess-1".to_string(), a1);
        f.registry.insert("sess-1".to_string(), a2);
        // Still one entry, not two
        assert_eq!(f.registry.len(), 1);
        assert!(f.registry.get("sess-1").is_some());
    }

    #[tokio::test]
    async fn test_session_ids_reflects_inserts_and_removes() {
        let mut f = RegistryFixture::new().await;
        let a1 = f.spawn_actor();
        let a2 = f.spawn_actor();
        f.registry.insert("alpha".to_string(), a1);
        f.registry.insert("beta".to_string(), a2);

        let ids = f.registry.session_ids();
        assert!(ids.contains(&"alpha".to_string()));
        assert!(ids.contains(&"beta".to_string()));

        f.registry.remove("alpha");
        let ids = f.registry.session_ids();
        assert!(!ids.contains(&"alpha".to_string()));
        assert!(ids.contains(&"beta".to_string()));
    }

    #[tokio::test]
    async fn test_list_sessions_empty_store() {
        let f = RegistryFixture::new().await;
        let req = ListSessionsRequest::new();
        let resp = f.registry.list_sessions(req).await.expect("list_sessions");
        assert!(resp.sessions.is_empty());
    }

    #[cfg(feature = "remote")]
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

    #[cfg(feature = "remote")]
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

    #[cfg(feature = "remote")]
    fn install_test_registration(fixture: &mut RegistryFixture, session_id: &str) -> u64 {
        let actor_ref = fixture.spawn_actor();
        fixture
            .registry
            .sessions
            .insert(session_id.to_string(), SessionActorRef::Local(actor_ref));
        let relay_ref = crate::agent::remote::EventRelayActor::spawn(
            crate::agent::remote::EventRelayActor::new(
                fixture.registry.config.event_sink.clone(),
                session_id.to_string(),
                "peer".to_string(),
                None,
                None,
            ),
        );
        let relay_actor_id = relay_ref.id().sequence_id();
        fixture.registry.relay_actor_ids.insert(
            session_id.to_string(),
            RemoteRelayRegistration {
                relay_actor_id,
                relay_dht_name: format!("relay::{session_id}::{relay_actor_id}"),
                registered_relay_names: Vec::new(),
                relay_ref,
                linked: false,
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
    #[cfg(feature = "remote")]
    #[tokio::test]
    async fn verification_older_than_the_last_outage_keeps_the_mark() {
        let mut fixture = RegistryFixture::new().await;
        let current = install_test_registration(&mut fixture, "remote-session");
        // Attachments are marked only for a remote session of the lost node.
        // A remote reference needs a bootstrapped swarm.
        crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
        let remote_ref = fixture.spawn_actor().into_remote_ref().await;
        fixture.registry.sessions.insert(
            "remote-session".to_string(),
            SessionActorRef::Remote(crate::agent::remote::RemoteSession {
                actor_ref: remote_ref,
                peer_label: "peer".to_string(),
                remote_node_id: Some("owner-node".to_string()),
                mesh: None,
                session_id: "remote-session".to_string(),
            }),
        );
        let epoch = fixture.registry.outage_epoch();
        assert_eq!(
            fixture
                .registry
                .mark_remote_attachments_unverified(Some("other-node")),
            0,
            "another node's connection loss marks nothing"
        );
        assert!(!fixture.registry.relay_actor_ids["remote-session"].unverified);
        assert_eq!(
            fixture
                .registry
                .mark_remote_attachments_unverified(Some("owner-node")),
            1
        );
        // The verification started from the first outage; a second one
        // happens before its answer is recorded.
        assert_eq!(
            fixture
                .registry
                .mark_remote_attachments_unverified(Some("owner-node")),
            0,
            "already marked"
        );
        assert!(fixture.registry.outage_epoch() > epoch);
        assert!(
            !fixture
                .registry
                .mark_remote_attachment_verified("remote-session", current, 1)
        );
        assert!(fixture.registry.relay_actor_ids["remote-session"].unverified);
        assert!(
            fixture
                .registry
                .mark_remote_attachment_verified("remote-session", current, 2)
        );
        assert!(!fixture.registry.relay_actor_ids["remote-session"].unverified);
        assert!(
            !fixture
                .registry
                .mark_remote_attachment_verified("remote-session", current + 1, 2),
            "another generation is not cleared"
        );
    }

    #[cfg(feature = "remote")]
    #[tokio::test]
    async fn invalidate_remote_attachment_ignores_stale_generation() {
        let mut fixture = RegistryFixture::new().await;
        let current = install_test_registration(&mut fixture, "remote-session");

        let invalidated = fixture
            .registry
            .invalidate_remote_attachment_if_current("remote-session", current + 1);

        assert!(invalidated.is_none());
        assert_eq!(
            fixture.registry.remote_attachment_id("remote-session"),
            Some(current)
        );
    }

    #[cfg(feature = "remote")]
    #[tokio::test]
    async fn invalidate_remote_attachment_removes_matching_generation_atomically() {
        let mut fixture = RegistryFixture::new().await;
        let current = install_test_registration(&mut fixture, "remote-session");

        let invalidated = fixture
            .registry
            .invalidate_remote_attachment_if_current("remote-session", current)
            .expect("matching generation should be removed");

        assert_eq!(invalidated.attachment_id, current);
        assert!(fixture.registry.get("remote-session").is_none());
        assert!(
            fixture
                .registry
                .remote_attachment_id("remote-session")
                .is_none()
        );
        cleanup_installed_remote_attachment(invalidated, false).await;
    }
}
