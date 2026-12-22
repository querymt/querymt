use crate::extension::{ModelSelection, ProviderRoute};
use crate::middleware::ModelProfile;
use crate::session::error::{SessionError, SessionResult};
use crate::session::provider_config::{ProviderConfigMode, resolve_provider_config};
use crate::session::store::{LLMConfig, Session, SessionExecutionConfig, SessionStore};
use arc_swap::ArcSwap;
use querymt::LLMParams;
use querymt::plugin::host::{PluginRegistry, ProviderBinding, ProviderResolver};
use querymt::providers::{BillingClass, ModelPricing};
use querymt::{
    LLMProvider,
    chat::{GenerationOptions, PromptCacheCapabilities},
    error::LLMError,
    plugin::LLMProviderFactory,
};
use querymt_agent_core::model::AgentMessage;
use querymt_agent_services::accounting::{
    BillingBasis, is_non_billable_oauth_provider, pricing_for, resolve_billing_basis,
};
use querymt_agent_services::model_heuristics::{OutputCaps, apply_system_cache_defaults};
use querymt_agent_services::model_info::get_model_info;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// Cached provider entry: `(config_id, provider_node_id, allow_mesh_fallback, provider)`.
///
/// `provider_node_id` is stored separately from `llm_configs` (in the `sessions`
/// table) so the same `config_id` can resolve to different providers depending
/// on which mesh node owns the session. `allow_mesh_fallback` is included so
/// toggling policy does not reuse a provider built under different routing rules.
struct ProviderCacheEntry {
    config_id: i64,
    provider_node_id: Option<String>,
    allow_mesh_fallback: bool,
    /// The provider and model `provider` was built for.
    provider_name: String,
    model: String,
    provider: Arc<dyn LLMProvider>,
}

/// Lock-free single-entry provider cache.  Reads (every turn) use `ArcSwap::load`,
/// writes (model switch, mesh fallback toggle) use `ArcSwap::store`.
type ProviderCache = Arc<ArcSwap<Option<ProviderCacheEntry>>>;

/// Prompt-cache declarations read from built providers, keyed by a hash of the
/// provider configuration (the hash is never persisted, so it does not expose
/// the API key). Lets a rebuild of a known configuration skip the probe.
type DeclarationCache = Arc<Mutex<HashMap<u64, PromptCacheCapabilities>>>;

/// A wrapper around a `SessionStore` that resolves providers dynamically.
///
/// # Provider Caching
///
/// Provider construction is cached at two levels:
///
/// 1. **Shared cache** (`cached_provider`): A single-entry cache used by
///    `build_provider_for_session`, keyed on `LLMConfig.id`, the provider node
///    and the mesh-fallback policy.
///
/// 2. **Per-handle cache** (`SessionHandle::cached_llm_provider`): Each
///    `SessionHandle` builds its provider once through `snapshot()` /
///    `build_provider_snapshot`, without reading the shared cache, and shares
///    it across its clones for the lifetime of the turn.
///
/// Neither cache prevents a second model instance; sharing a loaded model is
/// up to the provider plugin (the llama.cpp factory keeps a single-slot cache).
///
/// Model switches via the dashboard write a new `llm_config_id` to the DB but
/// take effect only when the **next** `SessionHandle` is constructed (i.e. the
/// next `run_prompt` call), not mid-turn.
pub struct SessionProvider {
    plugin_registry: Arc<PluginRegistry>,
    provider_resolver: Arc<dyn ProviderResolver>,
    history_store: Arc<dyn SessionStore>,
    initial_config: LLMParams,
    /// Lock-free single-entry provider cache keyed on `LLMConfig.id`.
    /// Uses a single-entry cache to ensure safe VRAM management for GPU models.
    cached_provider: ProviderCache,
    /// Prompt-cache declarations per provider configuration.
    declarations: DeclarationCache,
    /// `[agent.execution.prompt_cache] ttl_secs`: the lifetime default system
    /// cache hints request, capped at what the provider declares. 0 means the
    /// provider's default lifetime. Shared by clones, like the other runtime
    /// settings, because the agent builder sets it after the provider is shared.
    cache_ttl_secs: Arc<AtomicU32>,
    /// The model-selection port of the runtime, installed by the extension that
    /// provides it. Shared by clones, like the route.
    selection: Arc<ArcSwap<Option<Arc<dyn ModelSelection>>>>,
    /// Agent identifier used for `{{ agent_id }}` in system prompt templates.
    /// Set at build time via `with_agent_id` so that session creation can
    /// resolve per-agent template variables.
    pub agent_id: Option<String>,
    /// User-declared template variables (`[agent.vars]`) of this agent. Empty
    /// unless set at build time via `AgentConfigBuilder::with_template_vars`.
    pub(crate) template_vars: Arc<crate::template::TemplateVars>,
    /// The route to providers on other nodes and the state of the extension
    /// that provides it (the mesh). Shared by clones, like the other runtime
    /// settings, because the mesh is joined after the provider is shared.
    route: Arc<RouteSlot>,
}

/// The [`ProviderRoute`] port of a [`SessionProvider`] and the state its
/// provider keeps with it.
///
/// The provider is built before the runtime exists and its clones are shared
/// by member runtimes, so the port is kept here rather than looked up in the
/// runtime's `Ports`. The extension that provides the port installs it with
/// [`SessionProvider::set_provider_route`] and keeps its state in
/// [`SessionProvider::extension_state`].
struct RouteSlot {
    route: ArcSwap<Option<Arc<dyn ProviderRoute>>>,
    state: Mutex<querymt_agent_core::type_map::TypeMap>,
}

impl RouteSlot {
    fn new() -> Self {
        Self {
            route: ArcSwap::from_pointee(None),
            state: Mutex::default(),
        }
    }
}

/// Run blocking `work` as part of the caller's trace, under `span`.
///
/// A plain `spawn_blocking` does not carry the caller's tracing subscriber, so
/// the blocking thread falls back to its own default (a no-op one when the
/// subscriber is scoped to the caller's thread, as in capture-based tests).
/// `tracing-subscriber`'s registry releases a closing span's parent through the
/// *current thread's* default subscriber, so a span that closes on such a
/// thread never releases its parent. The parent then stays open forever and is
/// never exported. Carrying the subscriber over avoids that.
///
/// `span` is entered by value so it closes before the subscriber is unset
/// again, including when the awaiting future is dropped early.
///
/// TODO: `worktree.checkout` (`agent-services/src/worktree/repo_ops.rs`) works
/// around the same problem by cloning its span into the closure and
/// instrumenting the awaiting future. Move this helper somewhere shared with
/// `agent-services` and use it there too.
fn spawn_blocking_in_span<R: Send + 'static>(
    span: tracing::Span,
    work: impl FnOnce() -> R + Send + 'static,
) -> tokio::task::JoinHandle<R> {
    let subscriber = tracing::dispatcher::get_default(Clone::clone);
    tokio::task::spawn_blocking(move || {
        tracing::dispatcher::with_default(&subscriber, || {
            let _entered = span.entered();
            work()
        })
    })
}

impl SessionProvider {
    pub fn new(
        plugin_registry: Arc<PluginRegistry>,
        store: Arc<dyn SessionStore>,
        initial_config: LLMParams,
    ) -> Self {
        let provider_resolver: Arc<dyn ProviderResolver> = plugin_registry.clone();
        Self {
            plugin_registry,
            provider_resolver,
            history_store: store,
            initial_config,
            cached_provider: Arc::new(ArcSwap::from_pointee(None)),
            declarations: Arc::default(),
            cache_ttl_secs: Arc::default(),
            selection: Arc::new(ArcSwap::from_pointee(None)),
            agent_id: None,
            template_vars: Arc::default(),
            route: Arc::new(RouteSlot::new()),
        }
    }

    /// Installs the route to providers on other nodes (replacing an earlier
    /// one). Shared by clones.
    pub fn set_provider_route(&self, route: Arc<dyn ProviderRoute>) {
        self.route.route.store(Arc::new(Some(route)));
    }

    /// The route to providers on other nodes, when an extension provides one.
    #[must_use]
    pub fn provider_route(&self) -> Option<Arc<dyn ProviderRoute>> {
        (**self.route.route.load()).clone()
    }

    /// The state of type `T` that an extension keeps with this provider and
    /// its clones (the route's extension, the model-selection extension),
    /// made by `init` on first use.
    pub fn extension_state<T: Send + Sync + 'static>(
        &self,
        init: impl FnOnce() -> Arc<T>,
    ) -> Arc<T> {
        let mut state = self.route.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = state.get::<Arc<T>>() {
            return Arc::clone(existing);
        }
        let created = init();
        state.insert(Arc::clone(&created));
        created
    }

    /// Sets the lifetime default system cache hints request (seconds, 0 for the
    /// provider's default). Applies to providers built after the call.
    pub fn set_cache_ttl_secs(&self, ttl_secs: u32) {
        self.cache_ttl_secs.store(ttl_secs, Ordering::Relaxed);
    }

    /// Installs the model-selection port that added host-only providers to the
    /// registry (replacing an earlier one). Shared by clones.
    pub fn set_model_selection(&self, selection: Arc<dyn ModelSelection>) {
        self.selection.store(Arc::new(Some(selection)));
    }

    /// A session on a host-added provider (a pinned build) whose trust was withdrawn does not
    /// resolve: say which artifact it was, rather than only that the provider is unknown.
    fn explain_pinned_failure(&self, provider: &str, error: LLMError) -> LLMError {
        match self.withdrawn_pin(provider) {
            Some(artifact) => LLMError::InvalidRequest(format!(
                "provider `{provider}` runs the pinned build {artifact}, which is no longer trusted; trust it again to use this session"
            )),
            None => error,
        }
    }

    /// The artifact of a host-added provider name whose trust was withdrawn (no longer
    /// registered). Such a session runs nowhere else, not even on a mesh peer.
    fn withdrawn_pin(&self, provider: &str) -> Option<String> {
        let artifact = (**self.selection.load())
            .as_ref()
            .and_then(|selection| selection.pinned_artifact_of(provider))?;
        self.plugin_registry
            .added_provider(provider)
            .is_none()
            .then_some(artifact)
    }

    /// Whether `provider` and `model` are the agent's own configured model.
    pub fn is_profile_model(&self, provider: &str, model: &str) -> bool {
        self.initial_config.provider.as_deref() == Some(provider)
            && self.initial_config.model.as_deref() == Some(model)
    }

    /// The lifetime default system cache hints request (0: provider default).
    pub fn cache_ttl_secs(&self) -> u32 {
        self.cache_ttl_secs.load(Ordering::Relaxed)
    }

    pub fn with_provider_resolver(mut self, resolver: Arc<dyn ProviderResolver>) -> Self {
        self.provider_resolver = resolver;
        self
    }

    /// The provider-name resolver (caller: `querymt-agent-providers`).
    pub fn provider_resolver(&self) -> Arc<dyn ProviderResolver> {
        self.provider_resolver.clone()
    }

    /// The pruned config for listing the catalog of `binding` (caller: `querymt-agent-providers`).
    pub async fn catalog_listing_config(&self, binding: &ProviderBinding) -> SessionResult<String> {
        let mode = ProviderConfigMode::CatalogListing;
        let resolved = resolve_provider_config(binding, self.initial_config(), mode).await?;
        Ok(resolved.pruned_config_str)
    }

    /// Set the agent identifier used for `{{ agent_id }}` in system prompt
    /// templates.  Call at build time before wrapping in `Arc`.
    pub fn with_agent_id(mut self, id: Option<String>) -> Self {
        self.agent_id = id;
        self
    }

    /// Returns the initial `LLMParams` this provider was constructed with.
    ///
    /// Used by `ProviderHostActor` to forward the agent's custom parameters
    /// (e.g. `model_path`, `n_ctx`) when building a local provider on behalf
    /// of a remote mesh peer.  Without these params the friendly model name
    /// (e.g. `"qwen3-coder"`) cannot be resolved to a real GGUF path.
    pub fn initial_params(&self) -> &LLMParams {
        &self.initial_config
    }

    /// Fetch an existing session by ID
    pub async fn get_session(&self, session_id: &str) -> SessionResult<Option<Session>> {
        self.history_store.get_session(session_id).await
    }

    /// Load an existing session by ID
    pub async fn with_session(&self, session_id: &str) -> SessionResult<SessionHandle> {
        let session = self
            .get_session(session_id)
            .await?
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;
        SessionHandle::new(Arc::new(self.clone()), session).await
    }

    /// Create a new session with optional cwd and parent
    pub async fn create_session(
        &self,
        cwd: Option<std::path::PathBuf>,
        parent_session_id: Option<&str>,
        execution_config: &SessionExecutionConfig,
    ) -> SessionResult<SessionHandle> {
        // A parent given here always means delegation; other lineage goes
        // through `create_session_with_isolation_intent` explicitly.
        let fork_origin = parent_session_id.map(|_| crate::session::domain::ForkOrigin::Delegation);
        self.create_session_with_isolation_intent(
            cwd,
            parent_session_id,
            fork_origin,
            execution_config,
            None,
        )
        .await
    }

    /// Create a session whose non-runnable isolation barrier (when `intent`
    /// is present) is persisted atomically with the session row.
    pub async fn create_session_with_isolation_intent(
        &self,
        cwd: Option<std::path::PathBuf>,
        parent_session_id: Option<&str>,
        fork_origin: Option<crate::session::domain::ForkOrigin>,
        execution_config: &SessionExecutionConfig,
        intent: Option<crate::session::store::PendingForkIsolation>,
    ) -> SessionResult<SessionHandle> {
        let session = self
            .history_store
            .create_session_with_isolation_intent(
                None,
                cwd.clone(),
                parent_session_id.map(|s| s.to_string()),
                fork_origin,
                intent,
            )
            .await?;
        self.configure_new_session(session, cwd.as_deref(), execution_config)
            .await
    }

    /// Creates a workspace-less session bound to the authenticated peer
    /// `origin`, configured like any new session. Its callers are the mesh's.
    pub async fn create_peer_session(
        &self,
        origin: crate::session::domain_schedule::ScheduleOrigin,
        execution_config: &SessionExecutionConfig,
    ) -> SessionResult<SessionHandle> {
        let session = self.history_store.create_peer_session(origin).await?;
        let id = session.public_id.clone();
        let result = self
            .configure_new_session(session, None, execution_config)
            .await;
        if result.is_err()
            && let Err(error) = self.history_store.delete_session(&id).await
        {
            tracing::warn!(session_id = %id, %error, "failed to remove unconfigured peer session");
        }
        result
    }

    async fn configure_new_session(
        &self,
        mut session: crate::session::store::Session,
        cwd: Option<&std::path::Path>,
        execution_config: &SessionExecutionConfig,
    ) -> SessionResult<SessionHandle> {
        // Resolve session-specific template variables (cwd, datetime, …) in
        // system prompt strings before writing the config to the database.
        let resolved_config = {
            let mut builder = crate::template::SessionTemplateContext::builder();
            if let Some(p) = cwd {
                builder = builder.cwd(p);
            }
            if let Some(ref p) = self.initial_config.provider {
                builder = builder.provider(p.as_str());
            }
            if let Some(ref m) = self.initial_config.model {
                builder = builder.model(m.as_str());
            }
            if let Some(ref id) = self.agent_id {
                builder = builder.agent_id(id.as_str());
            }
            if self.provider_route().is_some_and(|route| route.has_mesh()) {
                builder = builder.has_mesh(true);
            }
            // Resolve the user-declared vars the prompts reference. Reading
            // files and running commands is async work, so it finishes here,
            // before the blocking closure starts.
            let vars = crate::template::resolve_template_vars(
                &self.template_vars,
                &self.initial_config.system,
                cwd,
                self.agent_id.as_deref().unwrap_or("agent"),
            )
            .await;
            // Parts appended after the configured ones (repository `.agents`
            // bodies) neither select vars nor see them.
            builder = builder
                .vars(vars)
                .vars_parts(self.template_vars.config_parts());
            // Building the context and rendering may run subprocesses (git,
            // `sw_vers`, the `sh -lc` command probe), so keep it off the
            // async executor. The `context_build` and `command_probe` spans
            // nest under the `resolve` span.
            let initial_config = self.initial_config.clone();
            let span = tracing::info_span!(
                "agent.session.template.resolve",
                session.id = %session.public_id,
            );
            spawn_blocking_in_span(span, move || {
                builder.build().resolve_params(&initial_config)
            })
            .await
            .map_err(|e| {
                SessionError::InvalidOperation(format!(
                    "System prompt template rendering task failed: {e}"
                ))
            })?
            .map_err(|e| {
                SessionError::InvalidOperation(format!(
                    "Failed to resolve system prompt templates: {e}"
                ))
            })?
        };

        let llm_config = self
            .history_store
            .create_or_get_llm_config(&resolved_config)
            .await?;
        self.history_store
            .set_session_llm_config(&session.public_id, llm_config.id)
            .await?;
        self.history_store
            .set_session_execution_config(&session.public_id, execution_config)
            .await?;
        session.llm_config_id = Some(llm_config.id);
        SessionHandle::new(Arc::new(self.clone()), session).await
    }

    pub fn history_store(&self) -> Arc<dyn SessionStore> {
        self.history_store.clone()
    }

    pub fn plugin_registry(&self) -> Arc<PluginRegistry> {
        self.plugin_registry.clone()
    }

    pub fn initial_config(&self) -> &LLMParams {
        &self.initial_config
    }

    /// Base parameters for a model selection.
    ///
    /// Selecting exactly the profile's provider and model keeps the profile's
    /// parameters; any other selection starts from an empty configuration so
    /// model-specific settings (for example `n_ctx`) do not leak across models.
    /// Callers layer the session's system prompt and reasoning effort on top.
    pub fn selection_params(&self, provider: &str, model: &str) -> LLMParams {
        let is_profile_model = self.initial_config.provider.as_deref() == Some(provider)
            && self.initial_config.model.as_deref() == Some(model);
        let base = if is_profile_model {
            self.initial_config.clone()
        } else {
            LLMParams::new()
        };
        base.provider(provider).model(model)
    }

    pub async fn build_provider_for_session(
        &self,
        session_id: &str,
    ) -> SessionResult<Arc<dyn LLMProvider>> {
        let config = self
            .history_store
            .get_session_llm_config(session_id)
            .await?
            .ok_or_else(|| {
                SessionError::InvalidOperation("Session has no LLM config".to_string())
            })?;

        // `parse_llm_config_row` always returns `provider_node_id: None` because
        // provider_node_id lives in the `sessions` table, not `llm_configs`.
        // Read it separately so mesh routing (Case 1) is actually triggered
        // for remote sessions.
        // Only a provider route gives a session a node to run on.
        let route = self.provider_route();
        let provider_node_id: Option<String> = if route.is_some() {
            self.history_store
                .get_session_provider_node_id(session_id)
                .await
                .unwrap_or(None)
        } else {
            None
        };

        let allow_mesh_fallback = route.as_ref().is_some_and(|route| route.fallback_enabled());

        // Check cache first - lock-free fast path for same config + provider_node_id + fallback policy
        {
            let cache = self.cached_provider.load();
            if let Some(ref entry) = **cache
                && entry.config_id == config.id
                && entry.provider_node_id.as_deref() == provider_node_id.as_deref()
                && entry.allow_mesh_fallback == allow_mesh_fallback
            {
                log::trace!(
                    "Provider cache hit for config_id={} ({}:{}) provider_node_id={:?} allow_mesh_fallback={}",
                    config.id,
                    config.provider,
                    config.model,
                    provider_node_id,
                    allow_mesh_fallback,
                );
                return Ok(Arc::clone(&entry.provider));
            }
        }

        // Cache miss or config/provider_node_id changed - build new provider
        log::debug!(
            "Provider cache miss for config_id={} ({}:{}) provider_node_id={:?} allow_mesh_fallback={}, building new provider",
            config.id,
            config.provider,
            config.model,
            provider_node_id,
            allow_mesh_fallback,
        );

        let req = ProviderRequest::new(&config.provider, &config.model)
            .with_params(config.params.as_ref())
            .with_session_id(session_id);
        let req = req.with_provider_node_id(provider_node_id.as_deref());

        let provider = self.build_provider(req).await?;

        // Update cache - this will drop the old provider if config changed. Another
        // model of the same provider was already dropped before this one was opened.
        self.cached_provider
            .store(Arc::new(Some(ProviderCacheEntry {
                config_id: config.id,
                provider_node_id,
                allow_mesh_fallback,
                provider_name: config.provider,
                model: config.model,
                provider: Arc::clone(&provider),
            })));

        Ok(provider)
    }

    /// Drop the cached provider when it runs another model of `provider_name`, before
    /// `model` is opened. A local model (`llama_cpp`) stays in device memory while any
    /// provider holds it, and the new one is fitted into what is free.
    fn release_other_model(&self, provider_name: &str, model: &str) {
        let holds_another = self
            .cached_provider
            .load()
            .as_ref()
            .as_ref()
            .is_some_and(|entry| entry.provider_name == provider_name && entry.model != model);
        if holds_another {
            self.cached_provider.store(Arc::new(None));
        }
    }

    /// Clear the global provider cache.
    ///
    /// This forces the next provider resolution to rebuild from current config/credentials.
    pub async fn clear_provider_cache(&self) {
        self.cached_provider.store(Arc::new(None));
    }

    /// Get pricing information for a session's model
    ///
    /// Returns `None` if:
    /// - The session doesn't have an LLM config
    /// - Pricing information is not available for the model
    pub async fn get_session_pricing(
        &self,
        session_id: &str,
    ) -> SessionResult<Option<ModelPricing>> {
        let llm_config = self
            .history_store
            .get_session_llm_config(session_id)
            .await?;

        Ok(llm_config.and_then(|config| {
            if is_non_billable_oauth_provider(&config.provider) {
                return None;
            }
            get_model_info(&config.provider, &config.model).map(|info| info.pricing)
        }))
    }

    /// Get pricing information for a specific provider and model
    pub fn get_pricing(provider: &str, model: &str) -> Option<ModelPricing> {
        pricing_for(provider, model)
    }

    /// Get LLM config by ID
    pub async fn get_llm_config(&self, config_id: i64) -> SessionResult<Option<LLMConfig>> {
        self.history_store.get_llm_config(config_id).await
    }

    /// Build an LLM provider from a [`ProviderRequest`].
    ///
    /// Infrastructure (plugin registry, mesh handle, mesh-fallback policy) is
    /// read from `&self`. The [`ProviderRequest`] carries per-call values:
    /// provider name, model, params, optional API-key override, session ID
    /// (for prompt-cache key substitution), and optional mesh node routing.
    ///
    /// Provider construction includes:
    /// - Routing to a remote `MeshChatProvider` when `provider_node_id` names a mesh peer
    /// - Looking up the factory from the plugin registry
    /// - Merging model and params into a builder config
    /// - Resolving API keys (respecting user's preferred auth method from dashboard)
    /// - Applying model-specific heuristic defaults
    /// - Falling back to the mesh when the provider is unavailable locally (requires `remote` feature)
    pub async fn build_provider(
        &self,
        req: ProviderRequest<'_>,
    ) -> SessionResult<Arc<dyn LLMProvider>> {
        self.build_provider_snapshot(req)
            .await
            .map(|built| built.provider)
    }

    pub(crate) async fn build_provider_snapshot(
        &self,
        req: ProviderRequest<'_>,
    ) -> SessionResult<ProviderSnapshot> {
        self.build_provider_snapshot_with_route(req, false).await
    }

    /// Builds the provider on this node, whatever node the request names.
    pub async fn build_local_provider_snapshot(
        &self,
        req: ProviderRequest<'_>,
    ) -> SessionResult<ProviderSnapshot> {
        self.build_provider_snapshot_with_route(req, true).await
    }

    async fn build_provider_snapshot_with_route(
        &self,
        req: ProviderRequest<'_>,
        local_only: bool,
    ) -> SessionResult<ProviderSnapshot> {
        let provider_name = req.provider_name;
        let model = req.model;
        let params = req.params;
        let api_key_override = req.api_key_override;
        let session_id = req.session_id;

        // With no route every node is this one and nothing falls back; with
        // one, a request that names no node is not explicitly local.
        let route = self.provider_route();
        let explicitly_local = local_only
            || route
                .as_ref()
                .is_none_or(|route| route.is_local_node(req.provider_node_id));
        // An owner-local selection can arrive with an explicit node ID from a viewer.
        // Resolve it locally, without falling back to another node on failure.
        if let (Some(route), Some(node_id)) = (&route, req.provider_node_id)
            && !explicitly_local
        {
            if !self.provider_resolver.allows_remote_fallback() {
                return Err(SessionError::InvalidOperation(format!(
                    "Provider '{}' is profile-locked and cannot be routed to mesh node '{}'",
                    provider_name, node_id
                )));
            }
            if let Some(built) = route.build_on_node(&req).await {
                return built;
            }
        }

        // ── Case 2: Try local provider ─────────────────────────────────────────
        let binding = self
            .provider_resolver
            .resolve(provider_name)
            .await
            .map_err(|error| self.explain_pinned_failure(provider_name, error));

        // The route may find the provider on another node (Case 3 below), so
        // we don't error-out immediately.
        let binding = match binding {
            Ok(binding) => binding,
            Err(local_error) => {
                // ── Case 3: Not available locally → optional mesh fallback ─────
                if !explicitly_local
                    && self.provider_resolver.allows_remote_fallback()
                    && self.withdrawn_pin(provider_name).is_none()
                    && let Some(route) = &route
                    && let Some(found) = route.fallback(&req, &local_error).await
                {
                    return found;
                }
                return Err(SessionError::ProviderError(local_error));
            }
        };

        self.release_other_model(provider_name, model);
        let factory = binding.factory.clone();
        let resolved_cfg = resolve_provider_config(
            &binding,
            &self.initial_config,
            ProviderConfigMode::Runtime {
                model,
                params,
                api_key_override,
                session_id,
            },
        )
        .await?;

        let settings = resolved_cfg.generation_settings;
        let output_caps = resolved_cfg.output_caps;
        let reasoning_effort = resolved_cfg.reasoning_effort;

        let builder_config = resolved_cfg.builder_config;
        let HintedConfig {
            config: pruned_config_str,
            provider: prebuilt,
        } = self
            .with_default_cache_hints(
                Arc::clone(&factory),
                resolved_cfg.pruned_config_str,
                self.cache_ttl_secs.load(Ordering::Relaxed),
            )
            .await?;
        let system_prompt = serde_json::from_str::<serde_json::Value>(&pruned_config_str)
            .ok()
            .and_then(|config| config.get("system").cloned());
        let pruned_keys = resolved_cfg.pruned_keys;
        let _use_oauth_resolver = resolved_cfg.use_oauth_resolver;

        if !pruned_keys.is_empty() {
            const MAX_KEYS_TO_LOG: usize = 50;
            let shown = pruned_keys.len().min(MAX_KEYS_TO_LOG);
            let suffix = if pruned_keys.len() > shown {
                format!(" (+{} more)", pruned_keys.len() - shown)
            } else {
                String::new()
            };

            log::warn!(
                "Pruned unsupported config keys for provider '{}': {}{}",
                provider_name,
                pruned_keys[..shown].join(", "),
                suffix
            );
        }

        // If OAuth was used, attach a resolver so expired tokens are refreshed
        // transparently on each request.
        //
        // We try the generic LLMProviderFactory path first: Extism providers
        // handle HTTP internally and accept set_key_resolver directly on the
        // LLMProvider. For native HTTP providers the generic path wraps the
        // inner HTTP provider in Arc before we can set the resolver, so we
        // fall back to the HTTPLLMProviderFactory path to set it on the inner
        // provider before wrapping.
        if _use_oauth_resolver {
            let initial_key = builder_config
                .get("api_key")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            let resolver = std::sync::Arc::new(super::oauth_key_resolver::OAuthKeyResolver::new(
                provider_name,
                &initial_key,
            ));

            // Generic path — works for Extism providers that implement set_key_resolver.
            let mut prebuilt = prebuilt;
            let mut provider = match prebuilt.take() {
                Some(provider) => provider,
                None => open_provider(&factory, pruned_config_str.clone()).await?,
            };
            provider.set_key_resolver(resolver.clone());

            if provider.key_resolver().is_some() {
                log::debug!(
                    "Attached OAuthKeyResolver via LLMProvider for '{}' (model: {})",
                    provider_name,
                    model
                );
                return Ok(ProviderSnapshot {
                    provider: Arc::from(provider),
                    settings,
                    output_caps,
                    reasoning_effort,
                    system_prompt,
                });
            }

            // Fallback for native HTTP providers: set the resolver on the inner
            // HTTPLLMProvider before it gets wrapped in Arc by the adapter.
            if let Some(http_factory) = factory.as_http() {
                let mut http_provider = http_factory.from_config(&pruned_config_str)?;
                http_provider.set_key_resolver(resolver);

                log::debug!(
                    "Attached OAuthKeyResolver via HTTPLLMProvider for '{}' (model: {})",
                    provider_name,
                    model
                );

                let adapter = querymt::adapters::LLMProviderFromHTTP::new(http_provider)
                    .with_name(provider_name);
                return Ok(ProviderSnapshot {
                    provider: Arc::from(Box::new(adapter) as Box<dyn LLMProvider>),
                    settings,
                    output_caps,
                    reasoning_effort,
                    system_prompt,
                });
            }

            // Neither path attached a resolver — return the provider as-is.
            log::warn!(
                "OAuthKeyResolver could not be attached for provider '{}' (model: {})",
                provider_name,
                model
            );
            return Ok(ProviderSnapshot {
                provider: Arc::from(provider),
                settings,
                output_caps,
                reasoning_effort,
                system_prompt,
            });
        }

        let provider = match prebuilt {
            Some(provider) => provider,
            None => open_provider(&factory, pruned_config_str).await?,
        };
        Ok(ProviderSnapshot {
            provider: Arc::from(provider),
            settings,
            output_caps,
            reasoning_effort,
            system_prompt,
        })
    }
}

/// A provider configuration after default cache hints were considered, with
/// the provider built from it when one is already at hand.
struct HintedConfig {
    config: String,
    provider: Option<Box<dyn LLMProvider>>,
}

/// How long the result of an open whose caller had gone is kept for the next
/// caller of the same open. What it holds, a loaded model, is freed after that.
const ORPHANED_OPEN_TTL: std::time::Duration = std::time::Duration::from_secs(30);

type OpenResult = Result<Box<dyn LLMProvider>, LLMError>;

/// What an open is told from another by: its factory and its configuration.
type OpenKey = (usize, String);

struct Orphan {
    id: u64,
    result: OpenResult,
}

/// The results of opens that finished after their caller had gone, until the
/// next caller of the same open claims them or [`ORPHANED_OPEN_TTL`] passes.
fn orphans() -> &'static Mutex<HashMap<OpenKey, Orphan>> {
    static ORPHANS: std::sync::OnceLock<Mutex<HashMap<OpenKey, Orphan>>> =
        std::sync::OnceLock::new();
    ORPHANS.get_or_init(Mutex::default)
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keeps `result` for the next caller of the open `key`, and frees it when
/// nobody claims it in time. Without a runtime to time it nothing could free
/// it, so it is dropped at once.
fn keep_orphan(key: OpenKey, result: OpenResult) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let replaced = locked(orphans()).insert(key.clone(), Orphan { id, result });
    drop(replaced);
    runtime.spawn(async move {
        tokio::time::sleep(ORPHANED_OPEN_TTL).await;
        // Only the entry this task was made for: a newer one has its own timer.
        let expired = {
            let mut orphans = locked(orphans());
            if orphans.get(&key).is_some_and(|orphan| orphan.id == id) {
                orphans.remove(&key)
            } else {
                None
            }
        };
        drop(expired);
    });
}

/// Where the result of one open goes: to its caller, or to the next caller of
/// the same open when its own has gone. Both ends settle under one lock, so the
/// result has exactly one owner whichever of them comes first.
enum Handoff {
    Running { abandoned: bool },
    Done(OpenResult),
    Taken,
}

/// The caller's end of an open. Dropping it, as a cancelled future does, hands
/// whatever the open produced to the next caller.
struct Opening {
    key: OpenKey,
    state: Arc<Mutex<Handoff>>,
}

impl Opening {
    fn take(&self) -> Option<OpenResult> {
        match std::mem::replace(&mut *locked(&self.state), Handoff::Taken) {
            Handoff::Done(result) => Some(result),
            _ => None,
        }
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        let mut state = locked(&self.state);
        match std::mem::replace(&mut *state, Handoff::Taken) {
            Handoff::Running { .. } => *state = Handoff::Running { abandoned: true },
            Handoff::Done(result) => keep_orphan(self.key.clone(), result),
            Handoff::Taken => {}
        }
    }
}

/// Opens a provider from `config` on a blocking thread.
///
/// `from_config` is synchronous and can take minutes: a native plugin loads its
/// model there, and may download files first. On the async executor it would
/// hold a worker thread, and the run building the provider could not see its
/// cancellation until the open returned. Dropping the returned future leaves the
/// open running on its own thread.
///
/// Opens of one factory run one at a time: the open holds its factory's gate
/// until `from_config` returns, also after the future was dropped. What an open
/// produced after its caller had gone, the provider or the error, is kept for
/// [`ORPHANED_OPEN_TTL`], and the next open of the same factory and
/// configuration, which waits (cancellably) for the gate, takes it instead of
/// opening again. A caller that asks again after giving up on a slow load, as a
/// mesh peer does, therefore gets that load, also from a plugin that keeps no
/// model of its own. A result is claimed once.
async fn open_provider(factory: &Arc<dyn LLMProviderFactory>, config: String) -> OpenResult {
    let gate = open_gate(factory).lock_owned().await;
    let key: OpenKey = (Arc::as_ptr(factory).cast::<()>() as usize, config);
    let claimed = locked(orphans()).remove(&key);
    if let Some(orphan) = claimed {
        return orphan.result;
    }
    let state = Arc::new(Mutex::new(Handoff::Running { abandoned: false }));
    let opening = Opening {
        key: key.clone(),
        state: Arc::clone(&state),
    };
    let factory = Arc::clone(factory);
    let span = tracing::Span::current();
    let open = move || {
        // Released after the result is placed, so whoever takes the gate next
        // finds an orphaned result.
        let _gate = gate;
        let result = factory.from_config(&key.1);
        let mut state = locked(&state);
        match &*state {
            Handoff::Running { abandoned: true } => {
                *state = Handoff::Taken;
                keep_orphan(key, result);
            }
            _ => *state = Handoff::Done(result),
        }
    };
    match spawn_blocking_in_span(span, open).await {
        Ok(()) => opening.take().unwrap_or_else(|| {
            Err(LLMError::PluginError(
                "provider open finished without a result".into(),
            ))
        }),
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(error) => Err(LLMError::PluginError(format!(
            "provider open task failed: {error}"
        ))),
    }
}

/// The gate [`open_provider`] holds while it opens a provider of `factory`.
/// One per factory instance, shared by every session provider.
fn open_gate(factory: &Arc<dyn LLMProviderFactory>) -> Arc<tokio::sync::Mutex<()>> {
    static GATES: std::sync::OnceLock<Mutex<HashMap<usize, Arc<tokio::sync::Mutex<()>>>>> =
        std::sync::OnceLock::new();
    let key = Arc::as_ptr(factory).cast::<()>() as usize;
    let mut gates = GATES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    Arc::clone(gates.entry(key).or_default())
}

#[expect(
    clippy::multiple_inherent_impl,
    reason = "baseline debt; split, do not copy"
)]
impl SessionProvider {
    /// Adds default cache hints to the system prompt when the provider
    /// declares explicit breakpoints.
    ///
    /// The declaration comes from a provider built without default hints. That
    /// build is returned for reuse unless the hints change the configuration,
    /// so a provider that declares nothing (every local-model provider) is
    /// built once. A known configuration skips the probe and is built once
    /// with its hints.
    async fn with_default_cache_hints(
        &self,
        factory: Arc<dyn LLMProviderFactory>,
        config: String,
        ttl_secs: u32,
    ) -> SessionResult<HintedConfig> {
        let unchanged = |config, provider| Ok(HintedConfig { config, provider });
        let mut value: serde_json::Value = serde_json::from_str(&config)
            .map_err(|e| SessionError::ProviderError(LLMError::from(e)))?;
        // Without a system prompt no default hint is due.
        if value.get("system").is_none() {
            return unchanged(config, None);
        }

        // The pruned configuration keeps only the keys the provider's schema
        // lists, so two providers can end up with the same text. What a
        // configuration declares depends on the provider that reads it.
        let key = {
            let mut hasher = DefaultHasher::new();
            factory.name().hash(&mut hasher);
            config.hash(&mut hasher);
            hasher.finish()
        };
        let known = self
            .declarations
            .lock()
            .ok()
            .and_then(|known| known.get(&key).copied());
        let (declaration, probe) = match known {
            Some(declaration) => (declaration, None),
            None => {
                let probe = open_provider(&factory, config.clone()).await?;
                let declaration = probe.capabilities().prompt_cache;
                if let Ok(mut known) = self.declarations.lock() {
                    known.insert(key, declaration);
                }
                (declaration, Some(probe))
            }
        };

        if !declaration.explicit_breakpoints {
            return unchanged(config, probe);
        }
        let before = value.clone();
        apply_system_cache_defaults(&mut value, &declaration, ttl_secs);
        if value == before {
            return unchanged(config, probe);
        }
        let hinted = serde_json::to_string(&value)
            .map_err(|e| SessionError::ProviderError(LLMError::from(e)))?;
        // The probe was built without the hints, so it cannot be reused.
        unchanged(hinted, None)
    }
}

impl Clone for SessionProvider {
    fn clone(&self) -> Self {
        Self {
            plugin_registry: self.plugin_registry.clone(),
            provider_resolver: self.provider_resolver.clone(),
            history_store: Arc::clone(&self.history_store),
            initial_config: self.initial_config.clone(),
            cached_provider: Arc::clone(&self.cached_provider),
            declarations: Arc::clone(&self.declarations),
            cache_ttl_secs: Arc::clone(&self.cache_ttl_secs),
            selection: Arc::clone(&self.selection),
            agent_id: self.agent_id.clone(),
            template_vars: Arc::clone(&self.template_vars),
            // Share the same slot so all clones see runtime updates.
            route: Arc::clone(&self.route),
        }
    }
}

/// The provider a run talks to and the facts about its model. Resolved once
/// per run by [`SessionHandle::resolve_model`] and fixed for the run; what the
/// run offers the model (its tools) is not part of it.
#[derive(Clone)]
pub struct ResolvedModel {
    pub(crate) provider: Arc<dyn LLMProvider>,
    /// Capabilities, output caps and configured effort.
    pub(crate) profile: Arc<ModelProfile>,
    /// The provenance the provider stamps on its output, read once when the
    /// model is resolved; `None` when it does not say (see
    /// [`SessionHandle::output_target`]).
    pub(crate) provenance: Option<querymt::chat::ChatOutputProvenance>,
}

impl ResolvedModel {
    /// A stand-in for a session whose provider could not be built, for the
    /// one run that can still make progress without it: native `/compact`
    /// (see `compact_history_with`). It has no capabilities and no
    /// provenance, and its provider fails every call with `reason`; nothing
    /// that sends a model request may be given one.
    pub(crate) fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            provider: Arc::new(UnavailableProvider {
                reason: reason.into(),
            }),
            profile: Arc::new(ModelProfile::default()),
            provenance: None,
        }
    }
}

/// The provider of [`ResolvedModel::unavailable`]: every call fails.
struct UnavailableProvider {
    reason: String,
}

impl UnavailableProvider {
    fn error(&self) -> LLMError {
        LLMError::ProviderError(format!("provider unavailable: {}", self.reason))
    }
}

#[async_trait::async_trait]
impl querymt::chat::ChatProvider for UnavailableProvider {
    async fn chat(
        &self,
        _call: &querymt::chat::ChatCall<'_>,
    ) -> Result<querymt::chat::ChatOutput, LLMError> {
        Err(self.error())
    }
}

#[async_trait::async_trait]
impl querymt::completion::CompletionProvider for UnavailableProvider {
    async fn complete(
        &self,
        _req: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, LLMError> {
        Err(self.error())
    }
}

#[async_trait::async_trait]
impl querymt::embedding::EmbeddingProvider for UnavailableProvider {
    async fn embed(&self, _input: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        Err(self.error())
    }
}

#[async_trait::async_trait]
impl LLMProvider for UnavailableProvider {}

/// The provider and model a compaction request is sent to, by name; see
/// [`SessionHandle::compaction_target`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompactionTarget {
    pub(crate) provider: String,
    pub(crate) model: String,
    /// The target's provider is the session's.
    is_session_provider: bool,
    /// The target is the session's own provider and model.
    is_session_model: bool,
}

impl CompactionTarget {
    /// The request goes to the provider the session itself talks to, so
    /// building it is the session's own provider build (and fails when that
    /// does).
    pub(crate) fn is_session_model(&self) -> bool {
        self.is_session_model
    }
}

/// Where one compaction request is sent and how it is billed; see
/// [`SessionHandle::build_compaction_model`].
pub(crate) struct CompactionModel {
    pub(crate) provider: Arc<dyn LLMProvider>,
    /// The provider's name, as the accounting attempts record it.
    pub(crate) provider_name: String,
    pub(crate) model: String,
    pub(crate) basis: BillingBasis,
    /// Output caps resolved with the provider (the configured `max_tokens`
    /// among them); `None` when unknown.
    pub(crate) output_caps: Option<OutputCaps>,
    /// The session's own provider and model, whose token counts calibrate
    /// the session's estimate margin.
    pub(crate) is_session_model: bool,
}

/// A provider built for a session, with what was resolved alongside it.
pub struct ProviderSnapshot {
    pub provider: Arc<dyn LLMProvider>,
    /// The `system` value of the provider's configuration, when it has one;
    /// the mesh estimates the quota of a hosted turn from it.
    #[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
    #[allow(dead_code, reason = "unused in some build configs")]
    pub system_prompt: Option<serde_json::Value>,
    pub settings: crate::agent::utils::genai::GenerationSettings,
    /// Output caps resolved with the provider; `None` when unknown.
    pub output_caps: Option<OutputCaps>,
    /// Reasoning effort the provider was configured with, when any.
    pub reasoning_effort: Option<querymt::chat::ReasoningEffort>,
}

impl ProviderSnapshot {
    /// The same snapshot over the provider `wrap` makes of this one.
    pub fn map_provider(
        mut self,
        wrap: impl FnOnce(Arc<dyn LLMProvider>) -> Arc<dyn LLMProvider>,
    ) -> Self {
        self.provider = wrap(self.provider);
        self
    }
}

/// A handle to an active session, providing access to the session's LLM provider
/// and message history.
///
/// This handle encapsulates the session state and provides methods for interacting
/// with the LLM and managing conversation history.
///
/// # Turn-pinned semantics
///
/// A `SessionHandle` captures the session's `LLMConfig` at construction time and
/// caches the resolved `LLMProvider` for reuse within a turn. Model switches
/// (e.g. via the dashboard) take effect on the **next** `run_prompt`, not mid-turn.
/// This avoids redundant DB lookups and ensures consistent provider/model identity
/// throughout a single execution cycle.
pub struct SessionHandle {
    provider: Arc<SessionProvider>,
    session: Session,
    /// LLM config resolved once at construction time (turn-pinned).
    llm_config: Option<LLMConfig>,
    /// Provider route resolved once at construction time (turn-pinned).
    provider_node_id: Option<String>,
    /// Session execution config resolved once at construction time (turn-pinned).
    execution_config: Option<SessionExecutionConfig>,
    /// Lazily cached LLM provider for this turn, shared by every clone of the
    /// handle. The handle is turn-pinned (config and route are immutable), so
    /// all clones resolve the same provider; sharing means it is built once per
    /// turn instead of once per clone (the state machine clones the handle on
    /// every step). A failed init is not cached, so retries still rebuild.
    cached_llm_provider: Arc<tokio::sync::OnceCell<ProviderSnapshot>>,
    /// Who asked for this turn, when it is not the host's own, and the
    /// context window to fall back on when the model reports none.
    principal: Option<(Arc<dyn crate::extension::TurnPrincipal>, Option<usize>)>,
}

impl Clone for SessionHandle {
    fn clone(&self) -> Self {
        Self {
            provider: self.provider.clone(),
            session: self.session.clone(),
            llm_config: self.llm_config.clone(),
            provider_node_id: self.provider_node_id.clone(),
            execution_config: self.execution_config.clone(),
            cached_llm_provider: Arc::clone(&self.cached_llm_provider),
            principal: self.principal.clone(),
        }
    }
}

impl SessionHandle {
    pub async fn new(provider: Arc<SessionProvider>, session: Session) -> SessionResult<Self> {
        // Initialized sessions expose the effective config and route in one atomic snapshot.
        let control_state = provider
            .history_store
            .get_session_control(&session.public_id)
            .await?;
        let (config_id, provider_node_id) = match control_state {
            Some(state) => (
                Some(state.effective_model.llm_config_id),
                state.effective_model.provider_node_id,
            ),
            None => (
                session.llm_config_id,
                provider
                    .history_store
                    .get_session_provider_node_id(&session.public_id)
                    .await?,
            ),
        };
        // Eagerly resolve the LLM config so callers never need a separate DB fetch.
        let llm_config = if let Some(config_id) = config_id {
            provider.get_llm_config(config_id).await?
        } else {
            None
        };
        let execution_config = provider
            .history_store
            .get_session_execution_config(&session.public_id)
            .await?;
        Ok(Self {
            provider,
            session,
            llm_config,
            provider_node_id,
            execution_config,
            cached_llm_provider: Arc::new(tokio::sync::OnceCell::new()),
            principal: None,
        })
    }

    /// The handle for a turn `principal` asked for. Never reuses a provider
    /// built outside this turn's route and metering. `TurnPrincipal::admit_session`
    /// calls it, so it is part of the principal contract and not of the
    /// kernel's private surface (design D6).
    #[must_use]
    pub fn with_principal(
        mut self,
        principal: Arc<dyn crate::extension::TurnPrincipal>,
        context_fallback: Option<usize>,
    ) -> Self {
        self.cached_llm_provider = Arc::new(tokio::sync::OnceCell::new());
        self.principal = Some((principal, context_fallback));
        self
    }

    /// The provider the session's turns build their models with. Read by the
    /// principals of the mesh.
    #[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
    #[allow(dead_code, reason = "unused in some build configs")]
    pub fn session_provider(&self) -> &Arc<SessionProvider> {
        &self.provider
    }

    /// The mesh node the session's model is pinned to, if any.
    pub fn provider_node_id(&self) -> Option<&str> {
        self.provider_node_id.as_deref()
    }

    /// Whether this principal's turn runs its model on another node: the
    /// prompting peer's own node, or a third node under the peer's pass or
    /// Full access. That node authorizes and meters the calls, so the host
    /// does neither.
    fn routes_to_peer_node(&self) -> bool {
        self.principal.as_ref().is_some_and(|(principal, _)| {
            principal.routes_off_host(self.provider_node_id.as_deref())
        })
    }

    /// Get the session information
    pub fn session(&self) -> &Session {
        &self.session
    }

    test_support_pub! {
    fn uses_explicit_mesh_provider(&self) -> bool {
        if self.principal.is_some() {
            return self.routes_to_peer_node();
        }
        let Some(route) = self.provider.provider_route() else {
            return false;
        };
        self.provider_node_id
            .as_deref()
            .is_some_and(|node| !route.is_local_node(Some(node)))
    }
    }

    /// A handle for the same session pinned to `model`, for tests that
    /// change the model between two requests of one run.
    #[cfg(test)]
    pub(crate) fn with_model_for_test(&self, model: &str) -> Self {
        let mut next = self.clone();
        if let Some(config) = next.llm_config.as_mut() {
            config.model = model.to_string();
        }
        next
    }

    /// Get the LLM config captured at handle creation time (turn-pinned).
    pub fn llm_config(&self) -> Option<&LLMConfig> {
        self.llm_config.as_ref()
    }

    /// The identity native replay is checked against for this session's model
    /// (`None` when no model is pinned: nothing native replays).
    ///
    /// A provider stamps its output with a protocol and an endpoint, which the
    /// session store does not record. The identity comes from the resolved
    /// model: the provenance the provider states for the configuration it was
    /// built with, so a reply stamped at another endpoint is sent in portable
    /// form.
    ///
    /// A provider that states nothing (an Extism plugin, a mesh provider, an
    /// OpenAI provider in Chat Completions mode) falls back to completing the
    /// identity from the latest stored output of the same provider and model in
    /// `history`. That fallback does not prove the endpoint is the one
    /// configured now; the provider that is sent the messages re-checks every
    /// output's provenance against its own configuration where it can.
    pub(crate) fn output_target(
        &self,
        model: &ResolvedModel,
        history: &[AgentMessage],
    ) -> Option<querymt_agent_core::model::OutputTarget> {
        self.llm_config
            .as_ref()
            .map(|llm| complete_output_target(llm, model.provenance.as_ref(), history))
    }

    /// Get the session execution config captured at handle creation time (turn-pinned).
    pub fn execution_config(&self) -> Option<&SessionExecutionConfig> {
        self.execution_config.as_ref()
    }

    /// The provider this turn talks to, built on first use.
    pub async fn provider(&self) -> SessionResult<Arc<dyn LLMProvider>> {
        self.snapshot()
            .await
            .map(|built| Arc::clone(&built.provider))
    }

    /// The provider with what was resolved alongside it, built on first use
    /// and shared by every clone of the handle. A failed build is not cached.
    async fn snapshot(&self) -> SessionResult<&ProviderSnapshot> {
        self.cached_llm_provider
            .get_or_try_init(|| async {
                let config = self.llm_config.as_ref().ok_or_else(|| {
                    SessionError::InvalidOperation("Session has no LLM config".to_string())
                })?;
                let request = ProviderRequest::new(&config.provider, &config.model)
                    .with_params(config.params.as_ref())
                    .with_session_id(&self.session.public_id);
                let request = request.with_provider_node_id(self.provider_node_id.as_deref());
                let request = match &self.principal {
                    Some((principal, _)) => principal.request_for(request),
                    None => request,
                };
                // A hosted turn runs on this node's providers under the peer's
                // grant and quotas. A turn on the peer's own model is routed
                // back to that node, which authorizes and meters it there.
                let hosted = self
                    .principal
                    .as_ref()
                    .filter(|_| !self.routes_to_peer_node());
                // Only the cold build is traced: the cached path is a pointer
                // read and must not add a span to every step.
                let span = tracing::info_span!(
                    "agent.provider.build",
                    provider = %config.provider,
                    model = %config.model,
                    // Filled in by `record_auth_source` during credential resolution.
                    auth.source = tracing::field::Empty,
                );
                let built = tracing::Instrument::instrument(
                    async {
                        if hosted.is_some() {
                            return self.provider.build_local_provider_snapshot(request).await;
                        }
                        self.provider.build_provider_snapshot(request).await
                    },
                    span,
                )
                .await?;
                if let Some((principal, context_fallback)) = hosted {
                    return principal.wrap_provider(
                        built,
                        (&config.provider, &config.model),
                        *context_fallback,
                    );
                }
                Ok(built)
            })
            .await
    }

    /// The provider this turn talks to and the facts about its model (output
    /// caps, what the provider honours per request, configured effort), both
    /// read from the same build.
    ///
    /// Builds (and caches) the provider if needed and returns the error when
    /// that fails: there is no empty profile to fall back on. A model switch
    /// builds a new handle and so a new model.
    pub(crate) async fn resolve_model(&self) -> SessionResult<ResolvedModel> {
        let built = self.snapshot().await?;
        Ok(ResolvedModel {
            provider: Arc::clone(&built.provider),
            provenance: built.provider.output_provenance(),
            profile: Arc::new(ModelProfile {
                caps: built.output_caps,
                capabilities: built.provider.capabilities(),
                reasoning_effort: built.reasoning_effort,
            }),
        })
    }

    /// The provider and model one compaction request is sent to, by name.
    ///
    /// `[agent.execution.compaction]` `provider` and `model` select them; what
    /// is left unset is the session's. Nothing is built, so this is what the
    /// compaction hooks are told before any provider exists.
    ///
    /// - Neither differs from the session's: the session's own pair.
    /// - Only the model differs: that model on the session's provider.
    /// - The provider is set: it needs a `model`, because the session's model
    ///   belongs to another provider. Loading a configuration file already
    ///   refuses that; this covers a configuration built in code.
    pub(crate) fn compaction_target(
        &self,
        policy: &crate::config::CompactionConfig,
    ) -> SessionResult<CompactionTarget> {
        let policy = Some(policy);
        // Hosted turns compact through their pinned, metered binding, not
        // through the owner's alternate compaction route.
        let policy = policy.filter(|_| self.principal.is_none());
        if let Some(policy) = policy {
            policy.validate().map_err(SessionError::InvalidOperation)?;
        }
        let session = self.llm_config.as_ref().ok_or_else(|| {
            SessionError::InvalidOperation("Session has no LLM config".to_string())
        })?;
        let provider = policy
            .and_then(|policy| policy.provider.as_deref())
            .unwrap_or(&session.provider);
        let provider_changed = provider != session.provider;
        let model = policy
            .and_then(|policy| policy.model.as_deref())
            .unwrap_or(&session.model);
        Ok(CompactionTarget {
            provider: provider.to_string(),
            model: model.to_string(),
            is_session_provider: !provider_changed,
            is_session_model: !provider_changed && model == session.model,
        })
    }

    /// Builds the provider for a [`CompactionTarget`], with what it is priced
    /// for. The same pair is what the request runs on and what its accounting
    /// attempts and span name, so the three cannot disagree.
    ///
    /// The session's own provider is reused when the target is the session's
    /// own pair. Another model is built with
    /// [`SessionProvider::selection_params`], so the session's own settings
    /// (system prompt, effort, a local model's context size) do not leak into
    /// a request for it. A model on the session's provider keeps the session's
    /// mesh node. Another provider drops the session's pinned node and is
    /// resolved like any provider: locally first, then on the mesh when mesh
    /// fallback is enabled and the provider is not available locally.
    pub(crate) async fn build_compaction_model(
        &self,
        target: &CompactionTarget,
    ) -> SessionResult<CompactionModel> {
        let (provider_name, model) = (target.provider.as_str(), target.model.as_str());
        if target.is_session_model {
            let built = self.snapshot().await?;
            return Ok(CompactionModel {
                provider: Arc::clone(&built.provider),
                provider_name: target.provider.clone(),
                model: target.model.clone(),
                basis: self.billing_basis_for_model(model),
                output_caps: built.output_caps,
                is_session_model: true,
            });
        }

        let (_, _, params) = crate::session::store::extract_llm_config_values(
            &self.provider.selection_params(provider_name, model),
        )?;
        let request = ProviderRequest::new(provider_name, model)
            .with_params(params.as_ref())
            .with_session_id(&self.session.public_id);
        let request = request.with_provider_node_id(if target.is_session_provider {
            self.provider_node_id.as_deref()
        } else {
            None
        });
        let span = tracing::info_span!(
            "agent.provider.build",
            provider = %provider_name,
            model = %model,
            compaction = true,
            auth.source = tracing::field::Empty,
        );
        let built =
            tracing::Instrument::instrument(self.provider.build_provider_snapshot(request), span)
                .await?;
        let oauth_backed = built.provider.key_resolver().is_some();
        Ok(CompactionModel {
            basis: resolve_billing_basis(provider_name, model, oauth_backed),
            output_caps: built.output_caps,
            provider: built.provider,
            provider_name: target.provider.clone(),
            model: target.model.clone(),
            is_session_model: false,
        })
    }

    /// Record the request settings on the chat span: the configured values
    /// with this request's applied overrides on top.
    pub(crate) fn record_generation_settings(
        &self,
        span: &tracing::Span,
        applied: GenerationOptions,
    ) {
        if let Some(built) = self.cached_llm_provider.get() {
            built.settings.with_overrides(applied).record(span);
        }
    }

    /// Get the session history as rich AgentMessages
    pub async fn get_agent_history(&self) -> SessionResult<Vec<AgentMessage>> {
        self.provider
            .history_store
            .get_history(&self.session.public_id)
            .await
    }

    /// Get the effective session history (post-compaction, no snapshot-only messages)
    pub async fn get_effective_agent_history(&self) -> SessionResult<Vec<AgentMessage>> {
        let mut messages = self
            .provider
            .history_store
            .get_effective_history(&self.session.public_id)
            .await?;
        let repaired = querymt_agent_core::model::repair_unmatched_tool_calls(&mut messages);
        if repaired > 0 {
            log::warn!(
                "Repaired {} unmatched tool call(s) while loading session {} history",
                repaired,
                self.session.public_id
            );
        }
        Ok(messages)
    }

    /// Persist an AgentMessage to the store
    pub(crate) async fn add_message(&self, message: AgentMessage) -> SessionResult<()> {
        self.provider
            .history_store
            .add_message(&self.session.public_id, message)
            .await
    }

    /// Execute a raw tool call without side effects
    pub async fn call_tool(
        &self,
        name: &str,
        args: serde_json::Value,
    ) -> Result<Vec<querymt::chat::ToolResultPart>, LLMError> {
        let provider = self.provider().await?;
        provider.call_tool(name, args).await
    }

    /// Get pricing information for this session's model.
    ///
    /// Returns `None` for non-billable OAuth providers or OAuth sessions
    /// (no per-token cost), or when pricing information is unavailable for the model.
    ///
    /// OAuth is detected by checking whether the cached provider has a key
    /// resolver attached — OAuth providers always do, static-key providers
    /// never do. This avoids threading a boolean through the provider stack.
    pub fn get_pricing(&self) -> Option<ModelPricing> {
        self.billing_basis().pricing
    }

    /// Billing class and pricing snapshot that apply to this session's
    /// provider/model right now. Subscription/OAuth-backed providers are
    /// `Excluded` and never carry catalog pricing; a model with no catalog
    /// entry is `Unknown`.
    pub fn billing_basis(&self) -> BillingBasis {
        self.billing_basis_inner(None)
    }

    /// Like [`Self::billing_basis`], but priced for `model` served by this
    /// session's provider (for example a dedicated compaction model).
    pub fn billing_basis_for_model(&self, model: &str) -> BillingBasis {
        self.billing_basis_inner(Some(model))
    }

    fn billing_basis_inner(&self, model: Option<&str>) -> BillingBasis {
        let oauth_backed = self
            .cached_llm_provider
            .get()
            .is_some_and(|provider| provider.provider.key_resolver().is_some());
        match self.llm_config.as_ref() {
            Some(config) => resolve_billing_basis(
                &config.provider,
                model.unwrap_or(&config.model),
                oauth_backed,
            ),
            None => BillingBasis {
                billing: if oauth_backed {
                    BillingClass::Excluded
                } else {
                    BillingClass::Unknown
                },
                pricing: None,
            },
        }
    }
}

/// Preferred authentication method for a provider.
///
/// Stored in the system keyring under `auth_method_{provider}` and used by
/// the credential resolution logic to determine the order in which OAuth,
/// stored API key, and environment variable sources are tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[typeshare::typeshare]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    #[serde(rename = "oauth")]
    OAuth,
    ApiKey,
    EnvVar,
}

impl std::fmt::Display for AuthMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthMethod::OAuth => write!(f, "oauth"),
            AuthMethod::ApiKey => write!(f, "api_key"),
            AuthMethod::EnvVar => write!(f, "env_var"),
        }
    }
}

impl std::str::FromStr for AuthMethod {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "oauth" => Ok(AuthMethod::OAuth),
            "api_key" => Ok(AuthMethod::ApiKey),
            "env_var" => Ok(AuthMethod::EnvVar),
            other => Err(format!("unknown auth method: {}", other)),
        }
    }
}

/// Read the preferred auth method for a provider from SecretStore.
pub(crate) async fn preferred_auth_method(
    provider_name: &str,
) -> SessionResult<Option<AuthMethod>> {
    let key = format!("auth_method_{provider_name}");
    let store = querymt_utils::secret_store::SecretStore::new_async()
        .await
        .map_err(|error| {
            SessionError::InvalidOperation(format!("Failed to open secret store: {error}"))
        })?;
    let value = store
        .run(move |store| store.try_get(&key))
        .await
        .map_err(|error| {
            SessionError::InvalidOperation(format!("Failed to read auth preference: {error}"))
        })?;
    Ok(value.and_then(|value| value.parse::<AuthMethod>().ok()))
}

/// Resolve an API key for a provider, respecting the user's preferred auth method.
///
/// The three credential sources are:
/// - **OAuth**: token from the system keyring (requires `oauth` feature)
/// - **Stored key**: API key set through ACP auth controls (stored in SecretStore under `env_var_name`)
/// - **Env var**: environment variable (e.g. `OPENAI_API_KEY`)
///
/// `env_var_name` may be `None` for OAuth-only providers (e.g. Codex). In that case
/// only the OAuth path is attempted; stored-key and env-var are skipped.
///
/// An absent or unreadable preference uses the default order: OAuth, stored key, env var.
/// Otherwise the preferred source is tried first, then the remaining sources in order.
/// Preference and stored-key errors are returned only if no credential source succeeds.
pub(crate) async fn resolve_api_key_with_preference(
    provider_name: &str,
    env_var_name: Option<&str>,
    preferred: SessionResult<Option<AuthMethod>>,
    use_oauth_resolver: &mut bool,
) -> SessionResult<Option<String>> {
    resolve_credential_chain(preferred, use_oauth_resolver, |method| async move {
        match method {
            AuthMethod::OAuth => {
                {
                    use querymt_utils::oauth::get_or_refresh_token;
                    match get_or_refresh_token(provider_name).await {
                        Ok(token) => {
                            log::debug!("Using OAuth token for provider: {}", provider_name);
                            return Ok(Some(token));
                        }
                        Err(error) => {
                            // Tokens are stored but unusable: the user is logged in
                            // and the login is broken. Falling back to another
                            // credential would hide that (and may bill a different
                            // account), so fail with the real reason. The failure
                            // is already logged once, at warn, by querymt-utils.
                            if let Some(refresh) =
                                querymt_utils::oauth::token_refresh_error(&error)
                            {
                                log::debug!(
                                    "OAuth refresh failed for {}: {}",
                                    provider_name,
                                    refresh
                                );
                                return Err(SessionError::CredentialRefresh {
                                    message: refresh.to_string(),
                                    relogin_required: refresh.relogin_required(),
                                });
                            }
                            log::debug!("OAuth unavailable for {}: {}", provider_name, error);
                        }
                    }
                }
            }
            AuthMethod::ApiKey => {
                if let Some(name) = env_var_name {
                    let store =
                        querymt_utils::secret_store::SecretStore::new_async().await.map_err(|error| {
                            SessionError::InvalidOperation(format!(
                                "Failed to open secret store: {error}"
                            ))
                        })?;
                    let stored_name = name.to_owned();
                    if let Some(key) = store.run(move |store| store.try_get(&stored_name)).await.map_err(|error| {
                        SessionError::InvalidOperation(format!(
                            "Failed to read stored API key for provider '{provider_name}': {error}"
                        ))
                    })? {
                        log::debug!(
                            "Using stored API key for provider: {} ({})",
                            provider_name,
                            name
                        );
                        return Ok(Some(key));
                    }
                    log::debug!("No stored API key for {} ({})", provider_name, name);
                }
            }
            AuthMethod::EnvVar => {
                if let Some(name) = env_var_name {
                    if let Ok(key) = std::env::var(name) {
                        log::debug!("Using env var for provider: {} ({})", provider_name, name);
                        return Ok(Some(key));
                    }
                    log::debug!("Env var {} not set", name);
                }
            }
        }
        Ok(None)
    })
    .await
}

/// Which credential a provider build used, as recorded in `auth.source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthSource {
    OAuth,
    ApiKey,
    EnvVar,
    /// An explicit `api_key_override` on the request.
    Override,
    /// An inline `api_key` in the provider config.
    Config,
    /// Stored OAuth tokens exist but could not be refreshed.
    OAuthRefreshFailed,
}

impl AuthSource {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::OAuth => "oauth",
            Self::ApiKey => "api_key",
            Self::EnvVar => "env_var",
            Self::Override => "override",
            Self::Config => "config",
            Self::OAuthRefreshFailed => "oauth_refresh_failed",
        }
    }
}

impl From<AuthMethod> for AuthSource {
    fn from(method: AuthMethod) -> Self {
        match method {
            AuthMethod::OAuth => Self::OAuth,
            AuthMethod::ApiKey => Self::ApiKey,
            AuthMethod::EnvVar => Self::EnvVar,
        }
    }
}

/// Record which credential source a provider build used on the current span.
///
/// Spans that want the attribute declare an empty `auth.source` field (tracing
/// field names must be literals, so each declaration repeats the name):
/// `agent.provider.build`, `remote.provider_host.build_provider_for_request`
/// and `remote.provider_host.contract_info`. Elsewhere (for example catalog
/// listing, which has no provider-build span) this is a no-op. Only the source
/// kind is recorded, never the credential.
pub(crate) fn record_auth_source(source: AuthSource) {
    tracing::Span::current().record("auth.source", source.as_str());
}

/// The replay identity of `llm`.
///
/// When the provider states its provenance (`provenance`), that is the
/// identity, all four fields of it: provider, protocol, model and endpoint are
/// exactly what it stamps on its own output, whatever name the session
/// configuration gives the provider (a logical alias) or the model. Without a
/// stated identity, the session's provider and model are used and the
/// protocol and endpoint, which the store does not record, are taken from the
/// latest output of the same provider and model in `history` (see
/// [`SessionHandle::output_target`]).
fn complete_output_target(
    llm: &LLMConfig,
    provenance: Option<&querymt::chat::ChatOutputProvenance>,
    history: &[AgentMessage],
) -> querymt_agent_core::model::OutputTarget {
    use querymt_agent_core::model::{MessagePart, OutputTarget};
    if let Some(stated) = provenance {
        let mut target = OutputTarget::new(stated.provider.clone(), stated.model.clone())
            .with_protocol(stated.protocol.clone())
            .with_endpoint(stated.endpoint.clone());
        // `fallback_provider_model` lets stored output that carries no
        // provenance replay natively when only its provider and model match
        // the target. That is a guess about an origin nobody recorded. A
        // provider that states its full identity is the case where the guess
        // is not needed and not safe: output without provenance may come from
        // any endpoint, so it is replayed in portable form (no encrypted
        // reasoning or signatures), and only output stamped with exactly this
        // identity replays natively.
        target.fallback_provider_model = false;
        return target;
    }
    let mut target = OutputTarget::new(llm.provider.clone(), llm.model.clone());
    target.protocol.clone_from(&llm.protocol);
    target.endpoint.clone_from(&llm.endpoint);
    if target.endpoint.is_empty() {
        let own = history
            .iter()
            .rev()
            .flat_map(|message| message.parts.iter().rev())
            .find_map(|part| match part {
                MessagePart::Output { output } => output.provenance.as_ref().filter(|origin| {
                    !origin.endpoint.is_empty()
                        && origin.provider == llm.provider
                        && origin.model == llm.model
                }),
                _ => None,
            });
        if let Some(origin) = own {
            target.protocol.clone_from(&origin.protocol);
            target.endpoint.clone_from(&origin.endpoint);
        }
    }
    target
}

/// True when `error` means stored OAuth tokens could not be refreshed.
fn is_oauth_refresh_failure(error: &SessionError) -> bool {
    matches!(error, SessionError::CredentialRefresh { .. })
}

async fn resolve_credential_chain<Fut>(
    preferred: SessionResult<Option<AuthMethod>>,
    use_oauth_resolver: &mut bool,
    mut lookup: impl FnMut(AuthMethod) -> Fut,
) -> SessionResult<Option<String>>
where
    Fut: std::future::Future<Output = SessionResult<Option<String>>>,
{
    let (preferred, mut first_error) = match preferred {
        Ok(method) => (method, None),
        Err(error) => (None, Some(error)),
    };
    let order = match preferred {
        Some(AuthMethod::OAuth) | None => {
            vec![AuthMethod::OAuth, AuthMethod::ApiKey, AuthMethod::EnvVar]
        }
        Some(AuthMethod::ApiKey) => {
            vec![AuthMethod::ApiKey, AuthMethod::EnvVar, AuthMethod::OAuth]
        }
        Some(AuthMethod::EnvVar) => {
            vec![AuthMethod::EnvVar, AuthMethod::ApiKey, AuthMethod::OAuth]
        }
    };

    for method in order {
        let is_oauth = method == AuthMethod::OAuth;
        match lookup(method).await {
            Ok(Some(key)) => {
                if is_oauth {
                    *use_oauth_resolver = true;
                }
                record_auth_source(method.into());
                return Ok(Some(key));
            }
            Ok(None) => {}
            // A broken OAuth login must not be masked by another credential.
            Err(error) if is_oauth && is_oauth_refresh_failure(&error) => {
                record_auth_source(AuthSource::OAuthRefreshFailed);
                return Err(error);
            }
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    first_error.map_or(Ok(None), Err)
}

/// Per-call parameters for building an LLM provider via
/// [`SessionProvider::build_provider`].
///
/// Infrastructure concerns (plugin registry, mesh handle, mesh-fallback policy)
/// live on [`SessionProvider`] and are accessed through `&self`. This struct
/// carries only the values that vary per request.
///
/// Use [`ProviderRequest::new`] for the common case — optional fields default
/// to sensible values (`params: None`, `api_key_override: None`,
/// `session_id: "standalone"`, `provider_node_id: None`).
pub struct ProviderRequest<'a> {
    /// Provider name (e.g. `"anthropic"`, `"openai"`).
    pub provider_name: &'a str,
    /// Model name (e.g. `"claude-sonnet-4-20250514"`, `"gpt-5"`).
    pub model: &'a str,
    /// Optional extra params JSON blob merged into the provider config.
    pub params: Option<&'a serde_json::Value>,
    /// Override the API key resolved from env/OAuth/keyring.
    pub api_key_override: Option<&'a str>,
    /// Session identifier for prompt-cache key substitution.
    /// Defaults to `"standalone"` for session-less contexts.
    pub session_id: &'a str,
    /// Route the call to a specific mesh node's `ProviderHostActor`.
    /// `None` (default) or `"local"` means local provider resolution.
    pub provider_node_id: Option<&'a str>,
    /// What the turn's principal carries for the provider route (the mesh
    /// reads a model pass for the node `provider_node_id` names from it).
    pub route_extras: Option<Arc<querymt_agent_core::type_map::TypeMap>>,
}

impl<'a> ProviderRequest<'a> {
    /// Create a request with only the required fields; optional fields use defaults.
    pub fn new(provider_name: &'a str, model: &'a str) -> Self {
        Self {
            provider_name,
            model,
            params: None,
            api_key_override: None,
            session_id: "standalone",
            provider_node_id: None,
            route_extras: None,
        }
    }

    pub fn with_params(mut self, params: Option<&'a serde_json::Value>) -> Self {
        self.params = params;
        self
    }

    pub fn with_api_key_override(mut self, api_key_override: Option<&'a str>) -> Self {
        self.api_key_override = api_key_override;
        self
    }

    pub fn with_session_id(mut self, session_id: &'a str) -> Self {
        self.session_id = session_id;
        self
    }

    pub fn with_provider_node_id(mut self, provider_node_id: Option<&'a str>) -> Self {
        self.provider_node_id = provider_node_id;
        self
    }

    /// Sets what the turn's principal carries for the provider route.
    pub fn with_route_extras(
        mut self,
        extras: Option<Arc<querymt_agent_core::type_map::TypeMap>>,
    ) -> Self {
        self.route_extras = extras;
        self
    }
}

#[cfg(test)]
#[expect(dead_code, unused_imports, reason = "unused in some build configs")]
mod tests {
    use super::fixtures::{InvalidConfigFactory, MockProvider};
    use super::*;
    use querymt::chat::{ChatCall, ChatOutput, ChatRole, FinishReason};
    use querymt::completion::{CompletionRequest, CompletionResponse};
    use querymt::error::LLMError;
    use querymt::plugin::LLMProviderFactory;
    use std::collections::HashMap;

    use tokio::sync::mpsc;
    use tokio_stream::wrappers::ReceiverStream;

    use crate::agent::core::AgentMode;
    use crate::agent::session_control::{SessionControlState, SessionModelBinding};
    use crate::test_utils::{MockSessionStore, empty_plugin_registry, mock_session};

    #[test]
    fn output_target_is_completed_from_the_latest_output_of_the_same_model() {
        use querymt::chat::ChatOutputProvenance;
        use querymt_agent_core::model::MessagePart;
        let llm = LLMConfig {
            id: 1,
            name: None,
            provider: "p".into(),
            model: "m".into(),
            protocol: String::new(),
            endpoint: String::new(),
            params: None,
            created_at: None,
            updated_at: None,
            provider_node_id: None,
        };
        let reply = |provider: &str, model: &str, endpoint: &str| {
            let mut message = AgentMessage::new("s".into(), ChatRole::Assistant);
            message.parts.push(MessagePart::Output {
                output: ChatOutput {
                    provenance: Some(ChatOutputProvenance {
                        provider: provider.into(),
                        protocol: "responses".into(),
                        model: model.into(),
                        endpoint: endpoint.into(),
                    }),
                    ..ChatOutput::default()
                },
            });
            message
        };

        // The latest reply of another model, and of another provider, is not
        // the identity of this one.
        let history = vec![
            reply("p", "m", "https://a"),
            reply("p", "other", "https://b"),
            reply("q", "m", "https://c"),
        ];
        let target = complete_output_target(&llm, None, &history);
        assert_eq!(target.endpoint, "https://a");
        assert_eq!(target.protocol, "responses");

        // Without a reply of its own the identity stays incomplete, which
        // never authorizes native replay.
        assert_eq!(complete_output_target(&llm, None, &[]).endpoint, "");
        assert_eq!(
            complete_output_target(&llm, None, &history[1..]).endpoint,
            "",
            "replies of other models do not complete it"
        );

        // What the provider states is the identity; the stored replies, which
        // may come from another endpoint, do not complete it.
        let stated = ChatOutputProvenance {
            provider: "p".into(),
            protocol: "chat".into(),
            model: "m".into(),
            endpoint: "https://now".into(),
        };
        let target = complete_output_target(&llm, Some(&stated), &history);
        assert_eq!(target.endpoint, "https://now");
        assert_eq!(target.protocol, "chat");
        assert_eq!(target.provider, "p");
        assert_eq!(target.model, "m");
        assert_eq!(
            complete_output_target(&llm, Some(&stated), &[]).endpoint,
            "https://now",
            "a stated identity needs no history"
        );
        assert!(
            !target.fallback_provider_model,
            "a stated identity never replays output of unknown origin natively"
        );
        assert!(
            complete_output_target(&llm, None, &history).fallback_provider_model,
            "without a stated identity the legacy comparison stays available"
        );

        // The session may name the provider by an alias; the stated identity,
        // which is what the output is stamped with, is used as it is.
        let aliased = LLMConfig {
            provider: "work-openai".into(),
            model: "alias-of-m".into(),
            ..llm
        };
        let target = complete_output_target(&aliased, Some(&stated), &[]);
        assert_eq!(target.provider, "p");
        assert_eq!(target.model, "m");

        // Output stamped with exactly that identity replays natively (its
        // reasoning signature is kept); the same output after the endpoint
        // moved, and output without provenance even from the same provider
        // and model, are portable.
        let replays = |provenance: Option<ChatOutputProvenance>| {
            use querymt::chat::{ChatOutputItem, ChatReasoningItem, ChatReasoningPart};
            let mut message = AgentMessage::new("s".into(), ChatRole::Assistant);
            message.source_provider = Some("p".into());
            message.source_model = Some("m".into());
            message.parts.push(MessagePart::Output {
                output: ChatOutput {
                    provenance,
                    items: vec![ChatOutputItem::Reasoning(ChatReasoningItem {
                        id: None,
                        summary: vec![ChatReasoningPart::text("visible")],
                        content: Vec::new(),
                        encrypted_content: None,
                        signature: Some("sig".into()),
                        status: None,
                        extensions: Default::default(),
                    })],
                    ..ChatOutput::default()
                },
            });
            let chat = message
                .to_chat_message_with_output_target(Some(&target), None)
                .unwrap();
            chat.output().and_then(|output| output.signature()) == Some("sig".to_string())
        };
        let at = |endpoint: &str| {
            Some(ChatOutputProvenance {
                endpoint: endpoint.into(),
                ..stated.clone()
            })
        };
        assert!(replays(at("https://now")));
        assert!(!replays(at("https://before")));
        assert!(!replays(None));
    }

    #[tokio::test]
    async fn handle_construction_uses_atomic_control_snapshot_during_model_transition() {
        let mut session = mock_session("transitioning-session");
        session.llm_config_id = Some(1);
        let config_b = LLMConfig {
            id: 2,
            name: None,
            provider: "remote-provider".to_string(),
            model: "model-b".to_string(),
            protocol: String::new(),
            endpoint: String::new(),
            params: None,
            created_at: None,
            updated_at: None,
            provider_node_id: None,
        };
        let binding_b = SessionModelBinding {
            model_id: "remote-provider/model-b".to_string(),
            provider: config_b.provider.clone(),
            model: config_b.model.clone(),
            llm_config_id: config_b.id,
            provider_node_id: Some("node-b".to_string()),
        };
        let control = SessionControlState {
            revision: 2,
            active_mode: AgentMode::Build,
            reasoning_effort: None,
            effective_model: binding_b.clone(),
            mode_models: HashMap::from([("build".to_string(), binding_b)]),
        };
        let mut store = MockSessionStore::new();
        store
            .expect_get_session_control()
            .withf(|id| id == "transitioning-session")
            .return_once(move |_| Ok(Some(control)))
            .times(1);
        store
            .expect_get_llm_config()
            .withf(|id| *id == 2)
            .return_once(move |_| Ok(Some(config_b)))
            .times(1);
        store.expect_get_session_provider_node_id().times(0);
        store
            .expect_get_session_execution_config()
            .returning(|_| Ok(None))
            .times(1);
        let (registry, _temp_dir) = empty_plugin_registry().expect("plugin registry");
        let provider = Arc::new(SessionProvider::new(
            Arc::new(registry),
            Arc::new(store),
            LLMParams::new().provider("mock").model("model-a"),
        ));

        let handle = SessionHandle::new(provider, session)
            .await
            .expect("construct handle");

        assert_eq!(handle.llm_config().unwrap().id, 2);
        assert_eq!(handle.provider_node_id.as_deref(), Some("node-b"));
    }

    /// Provider that only reports a prompt-cache declaration.
    struct DeclaringProvider(PromptCacheCapabilities);

    #[async_trait::async_trait]
    impl querymt::chat::ChatProvider for DeclaringProvider {
        async fn chat(&self, _call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
            Err(LLMError::NotImplemented("not used".into()))
        }

        fn capabilities(&self) -> querymt::chat::ChatCapabilities {
            querymt::chat::ChatCapabilities::NONE.with_prompt_cache(self.0)
        }
    }

    #[async_trait::async_trait]
    impl querymt::completion::CompletionProvider for DeclaringProvider {
        async fn complete(&self, _req: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
            Err(LLMError::NotImplemented("not used".into()))
        }
    }

    #[async_trait::async_trait]
    impl querymt::embedding::EmbeddingProvider for DeclaringProvider {
        async fn embed(&self, _input: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
            Err(LLMError::NotImplemented("not used".into()))
        }
    }

    impl LLMProvider for DeclaringProvider {}

    /// Factory for a provider with a fixed declaration; counts its builds.
    struct DeclaringFactory {
        name: &'static str,
        declaration: PromptCacheCapabilities,
        builds: std::sync::atomic::AtomicUsize,
    }

    impl DeclaringFactory {
        fn new(declaration: PromptCacheCapabilities) -> Self {
            Self {
                // A name no provider list has ever contained.
                name: "acme",
                declaration,
                builds: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn named(mut self, name: &'static str) -> Self {
            self.name = name;
            self
        }

        fn builds(&self) -> usize {
            self.builds.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl LLMProviderFactory for DeclaringFactory {
        fn name(&self) -> &str {
            self.name
        }

        fn config_schema(&self) -> String {
            "{}".into()
        }

        fn from_config(&self, _cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
            self.builds
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Box::new(DeclaringProvider(self.declaration)))
        }

        fn list_models<'a>(
            &'a self,
            _cfg: &str,
        ) -> querymt::plugin::Fut<'a, Result<Vec<String>, LLMError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    async fn session_provider() -> SessionProvider {
        provider_with_profile(LLMParams::new()).await
    }

    fn hinted_sections(config: &str) -> Vec<bool> {
        let value: serde_json::Value = serde_json::from_str(config).unwrap();
        let sections: Vec<querymt::params::SystemPrompt> =
            serde_json::from_value(value["system"].clone()).unwrap();
        sections.iter().map(|s| s.cache().is_some()).collect()
    }

    #[tokio::test]
    async fn declaring_provider_gets_hints_on_first_and_last_section_only() {
        let factory = Arc::new(DeclaringFactory::new(
            PromptCacheCapabilities::BREAKPOINTS.with_max_ttl_secs(3600),
        ));
        let config = r#"{"model":"m","system":["one","two","three","four"]}"#.to_string();

        let hinted = session_provider()
            .await
            .with_default_cache_hints(factory.clone(), config, 0)
            .await
            .unwrap();

        assert_eq!(hinted_sections(&hinted.config), [true, false, false, true]);
        // The probe was built without hints, so a second build carries them.
        assert!(hinted.provider.is_none());
        assert_eq!(factory.builds(), 1);
    }

    #[tokio::test]
    async fn single_section_gets_one_hint() {
        let factory = Arc::new(DeclaringFactory::new(PromptCacheCapabilities::BREAKPOINTS));
        let config = r#"{"model":"m","system":"only"}"#.to_string();

        let hinted = session_provider()
            .await
            .with_default_cache_hints(factory.clone(), config, 0)
            .await
            .unwrap();

        assert_eq!(hinted_sections(&hinted.config), [true]);
    }

    #[tokio::test]
    async fn provider_without_a_declaration_is_untouched_and_built_once() {
        // A plugin built before the declaration existed, or a local-model
        // provider: capabilities carry no `prompt_cache`.
        let factory = Arc::new(DeclaringFactory::new(PromptCacheCapabilities::NONE));
        let config = r#"{"model":"m","system":["one","two","three"]}"#.to_string();

        let hinted = session_provider()
            .await
            .with_default_cache_hints(factory.clone(), config.clone(), 3600)
            .await
            .unwrap();

        assert_eq!(hinted.config, config);
        // The probe is handed back for reuse: no second build.
        assert!(hinted.provider.is_some());
        assert_eq!(factory.builds(), 1);
    }

    #[tokio::test]
    async fn configuration_without_a_system_prompt_is_not_probed() {
        let factory = Arc::new(DeclaringFactory::new(PromptCacheCapabilities::BREAKPOINTS));
        let config = r#"{"model":"m"}"#.to_string();

        let hinted = session_provider()
            .await
            .with_default_cache_hints(factory.clone(), config.clone(), 0)
            .await
            .unwrap();

        assert_eq!(hinted.config, config);
        assert!(hinted.provider.is_none());
        assert_eq!(factory.builds(), 0);
    }

    #[tokio::test]
    async fn configured_lifetime_is_requested_up_to_the_declared_maximum() {
        let factory = Arc::new(DeclaringFactory::new(
            PromptCacheCapabilities::BREAKPOINTS.with_max_ttl_secs(1800),
        ));
        let config = r#"{"model":"m","system":["one","two"]}"#.to_string();

        let hinted = session_provider()
            .await
            .with_default_cache_hints(factory.clone(), config, 3600)
            .await
            .unwrap();

        let value: serde_json::Value = serde_json::from_str(&hinted.config).unwrap();
        for index in 0..2 {
            assert_eq!(
                value["system"][index]["cache"],
                serde_json::json!({"ephemeral": {"ttl_seconds": 1800}})
            );
        }
    }

    #[tokio::test]
    async fn known_configuration_skips_the_probe() {
        let factory = Arc::new(DeclaringFactory::new(PromptCacheCapabilities::BREAKPOINTS));
        let provider = session_provider().await;
        let config = r#"{"model":"m","system":["one","two"]}"#.to_string();

        let first = provider
            .with_default_cache_hints(factory.clone(), config.clone(), 0)
            .await
            .unwrap();
        let second = provider
            .with_default_cache_hints(factory.clone(), config, 0)
            .await
            .unwrap();

        // Only the first call probed; both yield the same hinted configuration.
        assert_eq!(factory.builds(), 1);
        assert_eq!(first.config, second.config);
        assert_eq!(hinted_sections(&second.config), [true, true]);
    }

    #[tokio::test]
    async fn providers_with_the_same_pruned_configuration_keep_their_own_declaration() {
        // Pruning leaves only the keys a schema lists, so two providers can
        // read the same text. The declaration of the first must not decide
        // what the second gets.
        let declaring =
            Arc::new(DeclaringFactory::new(PromptCacheCapabilities::BREAKPOINTS).named("alpha"));
        let silent = Arc::new(DeclaringFactory::new(PromptCacheCapabilities::NONE).named("beta"));
        let provider = session_provider().await;
        let config = r#"{"model":"m","system":["one","two"]}"#.to_string();

        let first = provider
            .with_default_cache_hints(declaring.clone(), config.clone(), 0)
            .await
            .unwrap();
        let second = provider
            .with_default_cache_hints(silent.clone(), config.clone(), 0)
            .await
            .unwrap();

        assert_eq!(hinted_sections(&first.config), [true, true]);
        assert_eq!(
            second.config, config,
            "no hints for a provider declaring none"
        );
        // The second provider was probed itself, not answered from the cache.
        assert_eq!(silent.builds(), 1);
    }

    /// A local model stays loaded while a provider holds it, so the cached provider lets go
    /// of its model before another one of the same provider is opened.
    #[tokio::test]
    async fn cached_provider_is_dropped_before_another_model_is_opened() {
        use crate::session::sqlite_storage::SqliteStorage;

        let registry = Arc::new(PluginRegistry::empty());
        registry.register_static(SlowFactory::new(0, false));
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("connect test storage"),
        );
        let initial = LLMParams::new().provider("slow").model("first");
        let provider = SessionProvider::new(registry, storage, initial);
        let session = provider
            .create_session(None, None, &Default::default())
            .await
            .expect("session");
        let cached = Arc::downgrade(
            &provider
                .build_provider_for_session(&session.session().public_id)
                .await
                .expect("provider"),
        );

        provider
            .build_local_provider_snapshot(ProviderRequest::new("slow", "first"))
            .await
            .expect("same model");
        assert!(cached.upgrade().is_some(), "the same model stays cached");

        provider
            .build_local_provider_snapshot(ProviderRequest::new("slow", "second"))
            .await
            .expect("another model");
        assert!(cached.upgrade().is_none());
    }

    #[tokio::test]
    async fn build_provider_preserves_typed_factory_error() {
        use crate::session::sqlite_storage::SqliteStorage;

        let registry = Arc::new(PluginRegistry::empty());
        registry.register_static(Arc::new(InvalidConfigFactory));
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("connect test storage"),
        );
        let provider = SessionProvider::new(registry, storage, LLMParams::new());

        let error = match provider
            .build_provider(ProviderRequest::new("invalid-config", "test-model"))
            .await
        {
            Ok(_) => panic!("factory construction should fail"),
            Err(error) => error,
        };

        assert!(matches!(
            error,
            SessionError::ProviderError(LLMError::InvalidRequest(message))
                if message == "bad provider config"
        ));
    }

    /// A route that answers every fallback with a mock provider and counts
    /// the fallbacks it was asked for.
    #[derive(Default)]
    struct FallbackRoute {
        fallbacks: AtomicU32,
    }

    #[async_trait::async_trait]
    impl ProviderRoute for FallbackRoute {
        fn is_local_node(&self, node: Option<&str>) -> bool {
            node == Some("local")
        }
        fn has_mesh(&self) -> bool {
            true
        }
        fn fallback_enabled(&self) -> bool {
            true
        }
        async fn build_on_node(
            &self,
            _request: &ProviderRequest<'_>,
        ) -> Option<SessionResult<ProviderSnapshot>> {
            None
        }
        async fn fallback(
            &self,
            _request: &ProviderRequest<'_>,
            _local_error: &LLMError,
        ) -> Option<SessionResult<ProviderSnapshot>> {
            self.fallbacks.fetch_add(1, Ordering::SeqCst);
            Some(Ok(ProviderSnapshot {
                provider: Arc::new(MockProvider::new()),
                system_prompt: None,
                settings: Default::default(),
                output_caps: None,
                reasoning_effort: None,
            }))
        }
        async fn stored_principal(
            &self,
            _host: &str,
            _peer: &str,
        ) -> Result<Arc<dyn crate::extension::TurnPrincipal>, crate::error::AgentError> {
            Err(crate::error::AgentError::MeshAccessDenied)
        }
    }

    /// A request that names no node may fall back to the route after the
    /// local build failed; one that names this node may not.
    #[tokio::test]
    async fn unpinned_request_falls_back_through_the_route() {
        use crate::session::sqlite_storage::SqliteStorage;

        let registry = Arc::new(PluginRegistry::empty());
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let provider = SessionProvider::new(registry, storage, LLMParams::new());
        let route = Arc::new(FallbackRoute::default());
        provider.set_provider_route(route.clone());

        let unpinned = provider
            .build_provider(ProviderRequest::new("absent-provider", "test-model"))
            .await;
        assert!(unpinned.is_ok());
        assert_eq!(route.fallbacks.load(Ordering::SeqCst), 1);

        let local = provider
            .build_provider(
                ProviderRequest::new("absent-provider", "test-model")
                    .with_provider_node_id(Some("local")),
            )
            .await;
        assert!(matches!(local, Err(SessionError::ProviderError(_))));
        assert_eq!(route.fallbacks.load(Ordering::SeqCst), 1);
    }

    async fn provider_with_profile(profile: LLMParams) -> SessionProvider {
        use crate::session::sqlite_storage::SqliteStorage;

        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("connect test storage"),
        );
        SessionProvider::new(Arc::new(PluginRegistry::empty()), storage, profile)
    }

    fn llama_profile() -> LLMParams {
        LLMParams::new()
            .provider("llama_cpp")
            .model("M")
            .max_tokens(16_384)
            .parameter("n_ctx", 32_768)
            .parameter("enable_thinking", false)
    }

    #[tokio::test]
    async fn selection_params_keeps_profile_parameters_for_profile_model() {
        let provider = provider_with_profile(llama_profile()).await;

        let params = provider.selection_params("llama_cpp", "M");

        assert_eq!(params, llama_profile());
        assert_eq!(params.max_tokens, Some(16_384));
        let custom = params.custom.expect("custom parameters are carried");
        assert_eq!(custom.get("n_ctx"), Some(&serde_json::json!(32_768)));
        assert_eq!(
            custom.get("enable_thinking"),
            Some(&serde_json::json!(false))
        );
    }

    #[tokio::test]
    async fn selection_params_drops_profile_parameters_for_other_model() {
        let provider = provider_with_profile(llama_profile()).await;

        let params = provider.selection_params("llama_cpp", "N");

        assert_eq!(params, LLMParams::new().provider("llama_cpp").model("N"));
        assert!(
            params.custom.is_none(),
            "n_ctx must not leak to other models"
        );
    }

    #[tokio::test]
    async fn selection_params_drops_profile_parameters_for_other_provider() {
        let provider = provider_with_profile(llama_profile()).await;

        let params = provider.selection_params("openai", "M");

        assert_eq!(params, LLMParams::new().provider("openai").model("M"));
    }

    // ── resolve_api_key_with_preference tests ─────────────────────────────────

    #[tokio::test]
    async fn resolve_env_fallback_or_first_storage_error() {
        for (pref_error, store_error, env_key, expected) in [
            (Some("preference"), None, Some("env"), Ok(Some("env"))),
            (None, Some("store init"), Some("env"), Ok(Some("env"))),
            (None, Some("store read"), Some("env"), Ok(Some("env"))),
            (
                Some("preference"),
                Some("store read"),
                None,
                Err("preference"),
            ),
            (Some("preference"), None, None, Err("preference")),
            (None, Some("store read"), None, Err("store read")),
            (None, None, None, Ok(None)),
        ] {
            let preferred = pref_error.map_or(Ok(None), |message| {
                Err(SessionError::InvalidOperation(message.into()))
            });
            let mut use_oauth = false;
            let result = resolve_credential_chain(preferred, &mut use_oauth, |method| {
                std::future::ready(match method {
                    AuthMethod::ApiKey => store_error.map_or(Ok(None), |message| {
                        Err(SessionError::InvalidOperation(message.into()))
                    }),
                    AuthMethod::EnvVar => Ok(env_key.map(str::to_string)),
                    AuthMethod::OAuth => Ok(None),
                })
            })
            .await;
            match expected {
                Ok(key) => assert_eq!(result.unwrap().as_deref(), key),
                Err(message) => assert!(matches!(
                    result, Err(SessionError::InvalidOperation(actual)) if actual == message
                )),
            }
            assert!(!use_oauth);
        }
    }

    #[tokio::test]
    async fn resolve_preference_order_and_short_circuit() {
        use AuthMethod::{ApiKey, EnvVar, OAuth};
        for (preferred, winner, expected) in [
            (None, EnvVar, vec![OAuth, ApiKey, EnvVar]),
            (Some(ApiKey), EnvVar, vec![ApiKey, EnvVar]),
            (Some(ApiKey), OAuth, vec![ApiKey, EnvVar, OAuth]),
            (Some(EnvVar), ApiKey, vec![EnvVar, ApiKey]),
            (Some(OAuth), OAuth, vec![OAuth]),
        ] {
            let mut attempted = Vec::new();
            let mut use_oauth = false;
            let result = resolve_credential_chain(Ok(preferred), &mut use_oauth, |method| {
                let result = if method == winner {
                    Ok(Some("key".into()))
                } else if method == ApiKey {
                    Err(SessionError::InvalidOperation("stored key".into()))
                } else {
                    Ok(None)
                };
                attempted.push(method);
                std::future::ready(result)
            })
            .await
            .unwrap();
            assert_eq!(result.as_deref(), Some("key"));
            assert_eq!(attempted, expected);
            assert_eq!(use_oauth, winner == OAuth);
        }
    }

    #[tokio::test]
    #[expect(
        clippy::excessive_nesting,
        reason = "baseline debt; split, do not copy"
    )]
    async fn resolve_records_auth_source_on_current_span() {
        use AuthMethod::{ApiKey, EnvVar, OAuth};
        use querymt_agent_services::tools::trace_support::genai_trace::{attr, capture_info};

        // (winner, oauth refresh failed, expected auth.source)
        for (winner, refresh_failed, expected) in [
            (OAuth, false, "oauth"),
            (ApiKey, false, "api_key"),
            (EnvVar, false, "env_var"),
            (OAuth, true, "oauth_refresh_failed"),
        ] {
            let (_, spans) = capture_info(async {
                let span = tracing::info_span!(
                    "agent.provider.build",
                    auth.source = tracing::field::Empty
                );
                tracing::Instrument::instrument(
                    async {
                        let mut use_oauth = false;
                        let result = resolve_credential_chain(Ok(None), &mut use_oauth, |method| {
                            let result = if refresh_failed && method == OAuth {
                                Err(SessionError::CredentialRefresh {
                                    message: "login expired".into(),
                                    relogin_required: true,
                                })
                            } else if method == winner {
                                Ok(Some("secret-key".to_string()))
                            } else {
                                Ok(None)
                            };
                            std::future::ready(result)
                        })
                        .await;
                        assert_eq!(result.is_err(), refresh_failed);
                    },
                    span,
                )
                .await;
            })
            .await;
            let span = spans
                .iter()
                .find(|s| s.name == "agent.provider.build")
                .expect("span exported");
            assert_eq!(
                attr(span, "auth.source").map(|v| v.to_string()),
                Some(expected.to_string())
            );
            // Only the source kind is exported, never the credential.
            assert!(!format!("{spans:?}").contains("secret-key"));
        }
    }

    #[tokio::test]
    async fn resolve_oauth_refresh_failure_does_not_fall_back() {
        use AuthMethod::{ApiKey, EnvVar, OAuth};
        for preferred in [None, Some(OAuth)] {
            let mut attempted = Vec::new();
            let mut use_oauth = false;
            let result = resolve_credential_chain(Ok(preferred), &mut use_oauth, |method| {
                let result = match method {
                    OAuth => Err(SessionError::CredentialRefresh {
                        message: "login expired".into(),
                        relogin_required: true,
                    }),
                    ApiKey | EnvVar => Ok(Some("fallback".into())),
                };
                attempted.push(method);
                std::future::ready(result)
            })
            .await;
            assert!(matches!(
                result,
                Err(SessionError::CredentialRefresh {
                    relogin_required: true,
                    ..
                })
            ));
            assert_eq!(attempted, vec![OAuth]);
            assert!(!use_oauth);
        }
    }

    #[tokio::test]
    async fn resolve_oauth_after_preference_error() {
        let mut use_oauth = false;
        let result = resolve_credential_chain(
            Err(SessionError::InvalidOperation("preference".into())),
            &mut use_oauth,
            |method| {
                assert_eq!(method, AuthMethod::OAuth);
                std::future::ready(Ok(Some("token".into())))
            },
        )
        .await
        .unwrap();
        assert_eq!(result.as_deref(), Some("token"));
        assert!(use_oauth);
    }

    #[test]
    fn static_pricing_omits_non_billable_oauth_providers() {
        assert!(SessionProvider::get_pricing("codex", "gpt-5").is_none());
        assert!(SessionProvider::get_pricing("kimi-code", "kimi-k2.5").is_none());
    }

    #[test]
    fn billing_basis_excludes_subscription_providers_without_catalog_pricing() {
        for provider in ["codex", "kimi-code"] {
            let basis = resolve_billing_basis(provider, "any-model", false);
            assert_eq!(basis.billing, BillingClass::Excluded);
            assert!(basis.pricing.is_none());
        }
        // An OAuth-resolved key on an otherwise metered provider is excluded too.
        let basis = resolve_billing_basis("openai", "gpt-5", true);
        assert_eq!(basis.billing, BillingClass::Excluded);
        assert!(basis.pricing.is_none());
    }

    #[test]
    fn helper_marks_non_billable_oauth_providers() {
        assert!(is_non_billable_oauth_provider("codex"));
        assert!(is_non_billable_oauth_provider("kimi-code"));
        assert!(!is_non_billable_oauth_provider("openai"));
    }

    /// Factory whose open takes `delay` on the calling thread, as a native
    /// plugin loading a model does, and fails after it when `fail` is set. It
    /// keeps no model: every call to `from_config` is a full load.
    struct SlowFactory {
        delay: std::time::Duration,
        fail: bool,
        builds: std::sync::atomic::AtomicUsize,
    }

    impl SlowFactory {
        fn new(delay_ms: u64, fail: bool) -> Arc<Self> {
            Arc::new(Self {
                delay: std::time::Duration::from_millis(delay_ms),
                fail,
                builds: std::sync::atomic::AtomicUsize::new(0),
            })
        }

        fn builds(&self) -> usize {
            self.builds.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl LLMProviderFactory for SlowFactory {
        fn name(&self) -> &str {
            "slow"
        }

        fn config_schema(&self) -> String {
            "{}".into()
        }

        fn from_config(&self, _cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
            self.builds
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(self.delay);
            if self.fail {
                return Err(LLMError::ProviderError("load failed".into()));
            }
            Ok(Box::new(DeclaringProvider(
                PromptCacheCapabilities::BREAKPOINTS,
            )))
        }

        fn list_models<'a>(
            &'a self,
            _cfg: &str,
        ) -> querymt::plugin::Fut<'a, Result<Vec<String>, LLMError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// Opens `config` and gives up while the open is still running.
    async fn open_and_give_up(factory: &Arc<dyn LLMProviderFactory>, config: &str) {
        let outcome = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            open_provider(factory, config.into()),
        )
        .await;
        assert!(outcome.is_err(), "the open must outlast its caller");
    }

    /// The caller that gave up on a slow load asks again: it gets the load that
    /// was running, not a second one, though the plugin keeps no model.
    #[tokio::test]
    async fn open_whose_caller_gave_up_is_claimed_by_the_next_caller() {
        let slow = SlowFactory::new(300, false);
        let factory: Arc<dyn LLMProviderFactory> = slow.clone();
        open_and_give_up(&factory, "claimed").await;
        let provider = open_provider(&factory, "claimed".into()).await;
        assert!(provider.is_ok());
        assert_eq!(slow.builds(), 1, "the load was not started again");
        // The result is claimed once.
        assert!(open_provider(&factory, "claimed".into()).await.is_ok());
        assert_eq!(slow.builds(), 2);
    }

    /// A load that fails after its caller left reports its own error to the
    /// next caller, once, instead of being replaced by a second attempt.
    #[tokio::test]
    async fn failure_of_an_open_whose_caller_gave_up_reaches_the_next_caller_once() {
        let slow = SlowFactory::new(300, true);
        let factory: Arc<dyn LLMProviderFactory> = slow.clone();
        open_and_give_up(&factory, "failing").await;
        let error = open_provider(&factory, "failing".into()).await.err();
        assert!(
            matches!(&error, Some(LLMError::ProviderError(message)) if message == "load failed"),
            "{error:?}"
        );
        assert_eq!(slow.builds(), 1);
        assert!(open_provider(&factory, "failing".into()).await.is_err());
        assert_eq!(slow.builds(), 2, "the error is not served twice");
    }

    /// Only what nobody was waiting for is kept: a caller that received its
    /// provider leaves nothing for a later one, which opens its own.
    #[tokio::test]
    async fn open_a_caller_received_is_not_kept_for_another() {
        let slow = SlowFactory::new(0, false);
        let factory: Arc<dyn LLMProviderFactory> = slow.clone();
        assert!(open_provider(&factory, "own".into()).await.is_ok());
        assert!(open_provider(&factory, "own".into()).await.is_ok());
        assert_eq!(slow.builds(), 2);
    }

    /// A kept result is not for a different configuration of the same factory.
    #[tokio::test]
    async fn orphaned_open_is_not_claimed_for_another_configuration() {
        let slow = SlowFactory::new(300, false);
        let factory: Arc<dyn LLMProviderFactory> = slow.clone();
        open_and_give_up(&factory, "first").await;
        assert!(open_provider(&factory, "second".into()).await.is_ok());
        assert_eq!(slow.builds(), 2);
        assert!(open_provider(&factory, "first".into()).await.is_ok());
        assert_eq!(
            slow.builds(),
            2,
            "the first configuration's result was kept"
        );
    }

    /// What nobody claims is dropped after the time limit, freeing the model.
    #[tokio::test(start_paused = true)]
    async fn unclaimed_open_is_dropped_after_the_time_limit() {
        // No factory has this address.
        let key: OpenKey = (0, "expiring".into());
        keep_orphan(
            key.clone(),
            Err(LLMError::ProviderError("unclaimed".into())),
        );
        tokio::task::yield_now().await;
        assert!(locked(orphans()).contains_key(&key));
        tokio::time::advance(ORPHANED_OPEN_TTL / 2).await;
        tokio::task::yield_now().await;
        assert!(
            locked(orphans()).contains_key(&key),
            "kept within the limit"
        );
        tokio::time::advance(ORPHANED_OPEN_TTL).await;
        tokio::task::yield_now().await;
        assert!(!locked(orphans()).contains_key(&key));
    }
}

/// Mock providers of this module's tests, shared with the packages that test their own
/// provider routes against a real `SessionProvider`.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    use super::*;
    use querymt::chat::{ChatCall, ChatOutput, FinishReason};
    use querymt::completion::{CompletionRequest, CompletionResponse};
    use querymt::error::LLMError;
    use querymt::plugin::LLMProviderFactory;
    use tokio::sync::mpsc;
    use tokio_stream::wrappers::ReceiverStream;

    /// Mock LLM provider for testing
    pub struct MockProvider {
        response_text: String,
        window: Option<std::num::NonZeroU64>,
    }

    impl Default for MockProvider {
        fn default() -> Self {
            Self::new()
        }
    }

    impl MockProvider {
        pub fn new() -> Self {
            Self {
                response_text: "Mock response".to_string(),
                window: None,
            }
        }

        #[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
        #[allow(dead_code, reason = "unused in some build configs")]
        pub fn with_response(response: String) -> Self {
            Self {
                response_text: response,
                window: None,
            }
        }

        /// A provider that reports a context window of `window` tokens.
        pub fn with_context_window(mut self, window: u64) -> Self {
            self.window = std::num::NonZeroU64::new(window);
            self
        }
    }

    // ChatOutput projection source for tests
    #[derive(Debug)]
    struct MockChatResponse {
        content: String,
    }

    impl std::fmt::Display for MockChatResponse {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.content)
        }
    }

    impl From<MockChatResponse> for ChatOutput {
        fn from(response: MockChatResponse) -> Self {
            ChatOutput::from_projections(
                None,
                Some(response.content),
                None,
                None,
                Some(FinishReason::Stop),
            )
        }
    }

    #[async_trait::async_trait]
    impl querymt::chat::ChatProvider for MockProvider {
        fn capabilities(&self) -> querymt::chat::ChatCapabilities {
            match self.window {
                Some(window) => querymt::chat::ChatCapabilities::NONE.with_context_window(window),
                None => querymt::chat::ChatCapabilities::NONE,
            }
        }

        async fn chat(&self, _call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
            Ok(MockChatResponse {
                content: self.response_text.clone(),
            }
            .into())
        }

        async fn chat_stream(
            &self,
            _call: &ChatCall<'_>,
        ) -> Result<querymt::chat::ChatStream, LLMError> {
            let (_tx, rx) = mpsc::channel(1);
            Ok(Box::pin(ReceiverStream::new(rx)))
        }
    }

    #[async_trait::async_trait]
    impl querymt::completion::CompletionProvider for MockProvider {
        async fn complete(&self, _req: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
            Err(LLMError::NotImplemented("Not implemented".into()))
        }
    }

    #[async_trait::async_trait]
    impl querymt::embedding::EmbeddingProvider for MockProvider {
        async fn embed(&self, _input: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
            Err(LLMError::NotImplemented("Not implemented".into()))
        }
    }

    impl LLMProvider for MockProvider {}

    pub struct InvalidConfigFactory;

    impl LLMProviderFactory for InvalidConfigFactory {
        fn name(&self) -> &str {
            "invalid-config"
        }

        fn config_schema(&self) -> String {
            "{}".into()
        }

        fn from_config(&self, _cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
            Err(LLMError::InvalidRequest("bad provider config".into()))
        }

        fn list_models<'a>(
            &'a self,
            _cfg: &str,
        ) -> querymt::plugin::Fut<'a, Result<Vec<String>, LLMError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }
}
