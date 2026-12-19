//! Session registry - manages session actors.
//!
//! Lives on the server layer. Not an actor — just a plain data structure
//! protected by a mutex (acceptable: only accessed for routing, not during execution).
//!
//! A session is stored as an `Arc<dyn SessionEndpoint>` (design D9); for a local
//! session the registry also keeps its `LocalSession`. What the mesh keeps about
//! a session hosted on another node (its event relay and the generation of the
//! attachment) is the mesh extension's state, not the registry's.

use crate::acp::protocol::{
    Error, ListSessionsRequest, ListSessionsResponse, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigSelectOption, SessionInfo, SessionMode,
    SessionModeState,
};
use crate::agent::agent_config::KernelContext;
use crate::agent::core::{AgentMode, SessionRuntime};
use crate::agent::local_session::LocalSession;
use crate::agent::session_actor::SessionActor;
use crate::extension::{SessionEndpoint, SessionObserver};
use crate::profile_host::ProfileMetadata;
use kameo::actor::ActorRef;
use std::collections::HashMap;
use std::sync::Arc;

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
///
/// `model_id` is the id the session reports when it is not `<provider>/<model>`: a recipe is
/// reported as `<provider>/recipe:<id>[@<variant>]` while the binding's model is the weights.
pub(crate) fn model_config_option(
    provider: &str,
    model: &str,
    provider_node_id: Option<&str>,
    model_id: Option<&str>,
) -> SessionConfigOption {
    let (id, model) = match model_id.and_then(|id| id.split_once('/')) {
        Some((_, shown)) => (model_id.unwrap_or_default().to_string(), shown),
        None => (format!("{provider}/{model}"), model),
    };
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
pub async fn register_prepared_session(
    registry: &Arc<tokio::sync::Mutex<SessionRegistry>>,
    prepared: &crate::agent::session_materializer::PreparedSession,
) -> Arc<dyn SessionEndpoint> {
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
pub async fn live_session(
    registry: &tokio::sync::Mutex<SessionRegistry>,
    session_id: &str,
) -> Option<Arc<dyn SessionEndpoint>> {
    loop {
        let session = registry.lock().await.get(session_id).cloned()?;
        match session.local() {
            Some(local) if !local.is_alive() => {
                local.actor().wait_for_shutdown().await;
                registry
                    .lock()
                    .await
                    .remove_local_if_same_actor(session_id, local.actor().id());
            }
            _ => return Some(session),
        }
    }
}

/// Manages session actors. Lives on the server layer.
pub struct SessionMaterialization {
    pub actor_ref: ActorRef<SessionActor>,
    pub runtime: Arc<SessionRuntime>,
}

/// The session observers of a runtime, shared between its registry and its
/// handle: the registry calls them, the handle fills the list when it installs
/// its extensions (before any session exists).
#[derive(Clone, Default)]
pub struct SessionObservers(Arc<parking_lot::RwLock<Vec<Arc<dyn SessionObserver>>>>);

impl SessionObservers {
    test_support_pub! {
    fn extend(&self, observers: &[Arc<dyn SessionObserver>]) {
        self.0.write().extend(observers.iter().cloned());
    }
    }

    fn registered(&self, session: &LocalSession) {
        for observer in self.0.read().iter() {
            observer.session_registered(session);
        }
    }

    fn removed(&self, session_id: &str) {
        for observer in self.0.read().iter() {
            observer.session_removed(session_id);
        }
    }
}

pub struct SessionRegistry {
    pub config: Arc<KernelContext>,
    sessions: HashMap<String, Arc<dyn SessionEndpoint>>,
    local_actor_refs: HashMap<String, ActorRef<SessionActor>>,
    /// One `LocalSession` per live local session (design D3, DEV-6): the
    /// observers get it, and its per-session state lives as long as it does.
    local_sessions: HashMap<String, LocalSession>,
    /// Told, under this registry's lock, of every local session registered or
    /// removed. The callbacks are synchronous and do not call the registry.
    observers: SessionObservers,
}

impl SessionRegistry {
    pub fn new(config: Arc<KernelContext>) -> Self {
        Self {
            config,
            sessions: HashMap::new(),
            local_actor_refs: HashMap::new(),
            local_sessions: HashMap::new(),
            observers: SessionObservers::default(),
        }
    }

    test_support_pub! {
    /// The list of observers this registry calls.
    fn observers(&self) -> SessionObservers {
        self.observers.clone()
    }
    }

    /// The `LocalSession`s of this registry, for a fixture that serves them.
    #[cfg(any(test, feature = "test-support"))]
    #[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
    #[allow(
        dead_code,
        reason = "only the mesh's test fixtures serve local sessions"
    )]
    pub fn local_sessions(&self) -> impl Iterator<Item = &LocalSession> {
        self.local_sessions.values()
    }

    /// Get the endpoint of a session for routing.
    pub fn get(&self, session_id: &str) -> Option<&Arc<dyn SessionEndpoint>> {
        self.sessions.get(session_id)
    }

    /// Clone endpoints for loaded sessions without awaiting while the registry is locked.
    pub(crate) fn get_many<'a>(
        &self,
        session_ids: impl IntoIterator<Item = &'a str>,
    ) -> HashMap<String, Arc<dyn SessionEndpoint>> {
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

    /// Insert a session endpoint into the registry, replacing the session's
    /// previous entry.
    pub fn insert(&mut self, session_id: String, endpoint: Arc<dyn SessionEndpoint>) {
        self.remove(&session_id);
        self.sessions.insert(session_id, endpoint);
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
    /// The endpoint for routing to the session.
    pub async fn register_prepared_session(
        &mut self,
        prepared: &crate::agent::session_materializer::PreparedSession,
    ) -> Arc<dyn SessionEndpoint> {
        // One `LocalSession` per live session: a session registered again with
        // the same actor keeps its own, another actor replaces it, and the
        // observers are told of the removal first.
        let session = match self.local_sessions.get(&prepared.session_id) {
            Some(existing) if existing.actor().id() == prepared.actor_ref.id() => existing.clone(),
            existing => {
                if existing.is_some() {
                    self.observers.removed(&prepared.session_id);
                }
                let session = LocalSession::with_events(
                    prepared.session_id.clone(),
                    prepared.actor_ref.clone(),
                    prepared.context.clone(),
                    prepared.events.clone(),
                );
                self.local_sessions
                    .insert(prepared.session_id.clone(), session.clone());
                session
            }
        };
        self.observers.registered(&session);
        let session_ref: Arc<dyn SessionEndpoint> = Arc::new(session);
        self.sessions
            .insert(prepared.session_id.clone(), session_ref.clone());
        self.local_actor_refs
            .insert(prepared.session_id.clone(), prepared.actor_ref.clone());

        session_ref
    }

    pub fn local_actor_ref(&self, session_id: &str) -> Option<&ActorRef<SessionActor>> {
        self.local_actor_refs.get(session_id)
    }

    pub fn remove_local_if_same_actor(
        &mut self,
        session_id: &str,
        id: kameo::actor::ActorId,
    ) -> bool {
        let same = self
            .sessions
            .get(session_id)
            .and_then(|session| session.local())
            .is_some_and(|local| local.actor().id() == id);
        if same {
            self.remove(session_id);
        }
        same
    }

    /// Remove a session from the registry.
    pub fn remove(&mut self, session_id: &str) -> Option<Arc<dyn SessionEndpoint>> {
        if self.local_sessions.remove(session_id).is_some() {
            self.observers.removed(session_id);
        }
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

    /// Return `(session_id, peer_label, remote_node_id)` tuples for all
    /// sessions served by another node.
    ///
    /// Used by the UI session-list handler to include remote sessions in the
    /// session picker alongside local (persisted) sessions.
    pub fn remote_sessions(&self) -> Vec<(String, String, Option<String>)> {
        self.sessions
            .iter()
            .filter(|(_, session)| session.is_remote())
            .map(|(id, session)| {
                (
                    id.clone(),
                    session.node_label().to_string(),
                    session.remote_node_id().map(str::to_owned),
                )
            })
            .collect()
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

// ══════════════════════════════════════════════════════════════════════════
//  Tests
// ══════════════════════════════════════════════════════════════════════════

/// The registry fixture of this module's tests, shared with the packages that
/// test their own session endpoints against a registry.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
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

    pub struct RegistryFixture {
        pub registry: SessionRegistry,
        _temp_dir: tempfile::TempDir,
    }

    impl RegistryFixture {
        pub async fn new() -> Self {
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

        pub fn spawn_actor(&self) -> kameo::actor::ActorRef<SessionActor> {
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
}

#[cfg(test)]
#[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
#[allow(dead_code, unused_imports, reason = "unused in some build configs")]
mod tests {
    use super::fixtures::RegistryFixture;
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

    fn local(
        f: &RegistryFixture,
        actor: kameo::actor::ActorRef<SessionActor>,
    ) -> Arc<dyn SessionEndpoint> {
        Arc::new(LocalSession::new(
            "test-session",
            actor,
            f.registry.config.clone(),
        ))
    }

    // ── Unit tests ───────────────────────────────────────────────────────────

    #[tokio::test]
    async fn stopped_actor_cleanup_does_not_evict_replacement() {
        let mut f = RegistryFixture::new().await;
        let old = f.spawn_actor();
        let fresh = f.spawn_actor();
        f.registry
            .sessions
            .insert("test-session".into(), local(&f, fresh.clone()));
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
        f.registry
            .insert("test-session".into(), local(&f, actor.clone()));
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
        f.registry
            .insert("test-session".into(), local(&f, fresh.clone()));
        assert!(
            !f.registry
                .remove_local_if_same_actor("test-session", old.id())
        );
        assert!(
            f.registry
                .get("test-session")
                .and_then(|session| session.local())
                .is_some_and(|session| session.actor().id() == fresh.id())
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
        f.registry
            .insert("sess-1".to_string(), local(&f, actor_ref));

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
            f.registry.insert(format!("sess-{i}"), local(&f, actor_ref));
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
        f.registry
            .insert("sess-1".to_string(), local(&f, actor_ref));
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
        f.registry.insert("sess-1".to_string(), local(&f, a1));
        f.registry.insert("sess-1".to_string(), local(&f, a2));
        // Still one entry, not two
        assert_eq!(f.registry.len(), 1);
        assert!(f.registry.get("sess-1").is_some());
    }

    #[tokio::test]
    async fn test_session_ids_reflects_inserts_and_removes() {
        let mut f = RegistryFixture::new().await;
        let a1 = f.spawn_actor();
        let a2 = f.spawn_actor();
        f.registry.insert("alpha".to_string(), local(&f, a1));
        f.registry.insert("beta".to_string(), local(&f, a2));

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
}

/// [`model_config_option`] for the tests of `querymt-agent-providers`.
#[cfg(any(test, feature = "test-support"))]
// Reason: a test-support wrapper after the test module, so the kernel check counts no line of it (DEV-140).
#[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
#[allow(
    clippy::items_after_test_module,
    reason = "test-support item after the test mod"
)]
pub fn model_config_option_for_tests(
    provider: &str,
    model: &str,
    provider_node_id: Option<&str>,
    model_id: Option<&str>,
) -> SessionConfigOption {
    model_config_option(provider, model, provider_node_id, model_id)
}
