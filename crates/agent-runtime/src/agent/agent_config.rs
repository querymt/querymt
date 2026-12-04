//! Shared agent configuration and infrastructure.
//!
//! `AgentConfig` is constructed once at build time and wrapped in `Arc`.
//! It holds all shared/immutable state that session actors need. It is NOT
//! an actor — it has no lifecycle or message processing needs.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex as StdMutex};

use arc_swap::ArcSwap;
use kameo::actor::ActorRef;
use querymt::chat::ReasoningEffort;

use crate::acp::client_bridge::ClientBridgeSender;
use crate::acp::protocol::AuthMethod;
use crate::agent::core::{AgentMode, SnapshotPolicy, ToolConfig};
use crate::agent::session_mcp::SessionMcpAttachmentSource;
use crate::config::{DelegationWaitPolicy, McpServerConfig, RuntimeExecutionPolicy, ToolRef};
use crate::delegation::roster::AgentRoster;
use crate::hooks::Hooks;
use crate::middleware::{CompositeDriver, Middleware};
use crate::session::backend::StorageBackend;
use crate::session::compaction::SessionCompaction;
use crate::session::provider::SessionProvider;
use crate::session::store::SessionExecutionConfig;
use crate::tools::ToolRegistry;
use querymt_agent_core::events::{AgentEventKind, DurableEvent};
use querymt_agent_index::WorkspaceIndexManagerActor;
use querymt_agent_services::event_sink::EventSink;

/// A tool the session offers, with its source.
#[derive(Debug, Clone)]
pub struct OfferedTool {
    pub tool: querymt::chat::Tool,
    pub source: crate::control::tool_inventory::ToolSource,
}

/// What a tool name of a model request was offered as: the MCP tool of one
/// server (with the definition the model saw), or a built-in or provider tool.
#[derive(Clone)]
pub(crate) enum OfferedBinding {
    Mcp(Arc<querymt::mcp::adapter::McpToolAdapter>),
    Other,
}

/// The binding of every name a model request offered, taken from the same
/// MCP snapshot as the request's tool list. A call of that request runs what
/// its name was bound to, never what the name resolves to later.
#[derive(Clone, Default)]
pub(crate) struct OfferedBindings(HashMap<String, OfferedBinding>);

impl OfferedBindings {
    pub(crate) fn get(&self, name: &str) -> Option<&OfferedBinding> {
        self.0.get(name)
    }

    /// Keep only the names `keep` accepts (the request's final tool list).
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.0.retain(|name, _| keep(name));
    }
}

/// The tools a session offers (by name) and the ones it leaves out, see
/// [`AgentConfig::tool_inventory`].
#[derive(Debug, Clone)]
pub struct ToolInventory {
    pub offered: Vec<OfferedTool>,
    pub left_out: Vec<crate::control::tool_inventory::LeftOutTool>,
}

#[derive(Clone)]
#[doc(hidden)]
pub struct SessionBridgeRoute {
    pub bridge: ClientBridgeSender,
}

impl AgentConfig {
    pub(crate) async fn build_session_title_provider(
        &self,
        session_id: &str,
    ) -> crate::session::error::SessionResult<Option<crate::session::provider::ProviderSnapshot>>
    {
        let Some(config) = &self.session_title else {
            return Ok(None);
        };
        // Bound the output at build time too: most providers do not advertise a
        // per-request cap. Only this snapshot gets these params, not the chat provider.
        let params = serde_json::json!({
            "max_tokens": crate::agent::session_title::CONFIG_MAX_TOKENS,
        });
        let request =
            crate::session::provider::ProviderRequest::new(&config.provider, &config.model)
                .with_params(Some(&params))
                .with_session_id(session_id);
        // Never route to or fall back on a mesh peer; without `remote` every
        // resolution is already local.
        #[cfg(feature = "remote")]
        let snapshot = self.provider.build_local_provider_snapshot(request).await;
        #[cfg(not(feature = "remote"))]
        let snapshot = self.provider.build_provider_snapshot(request).await;
        snapshot.map(Some)
    }

    #[cfg(feature = "remote")]
    pub(crate) fn fallback_context_tokens(&self) -> Option<usize> {
        self.middleware_drivers
            .iter()
            .find_map(|driver| driver.fallback_context_tokens())
    }

    /// Workspace-query capability for a locally hosted session.
    ///
    /// Returns the transport connection currently attached to the session on
    /// this node, if any. Sessions hosted on remote nodes never have an entry
    /// in the local route table, so they report no capability.
    pub(crate) fn workspace_query_bridge_for_session(
        &self,
        session_id: &str,
    ) -> Option<ClientBridgeSender> {
        self.session_bridges
            .lock()
            .ok()
            .and_then(|bridges| bridges.get(session_id).map(|route| route.bridge.clone()))
    }
}

/// Shared agent configuration and infrastructure.
///
/// Constructed once at build time. Wrapped in `Arc` and passed to each
/// `SessionActor` at spawn. Not an actor — no lifecycle, no message processing.
///
/// For rare agent-wide config changes (e.g., updating tool policy across all sessions),
/// the server layer broadcasts messages to all active session actors.
#[derive(Clone)]
pub struct AgentConfig {
    // ── Infrastructure (Arc, thread-safe) ────────────────────────
    pub provider: Arc<SessionProvider>,
    /// Immutable title service settings for this owner/profile.
    pub session_title: Option<crate::config::SessionTitleConfig>,
    pub storage: Arc<dyn StorageBackend>,
    pub event_sink: Arc<EventSink>,
    /// The members this agent can delegate to. `Some` for a runtime's root,
    /// `None` for a member (members cannot delegate onward).
    pub roster: Option<Arc<AgentRoster>>,
    pub delegate_model_overrides: crate::delegation::DelegateModelOverrideStore,
    pub workspace_manager_actor: ActorRef<WorkspaceIndexManagerActor>,
    pub session_bridges: Arc<StdMutex<HashMap<String, SessionBridgeRoute>>>,

    // ── Defaults (used when spawning new sessions) ───────────────
    /// Shared live reference to the default agent mode.
    /// Session actors read this at spawn time to get the current mode.
    pub default_mode: Arc<StdMutex<AgentMode>>,
    /// Shared live reference to the default reasoning effort.
    /// Lock-free reads via `ArcSwap`. `None` = use model heuristic defaults.
    pub default_reasoning_effort: Arc<ArcSwap<Option<ReasoningEffort>>>,
    pub tool_config: ToolConfig,
    /// Immutable after build; shared (not copied) with tool-aware middleware.
    pub tool_registry: Arc<ToolRegistry>,
    /// Agent-level skill state. When set, every turn binds a session-owned
    /// `skill` tool from it (see `ToolSet`); the tool is deliberately absent
    /// from `tool_registry`.
    pub skill_catalog: Option<Arc<crate::skills::SkillCatalog>>,
    pub middleware_drivers: Vec<Arc<dyn Middleware>>,
    pub auth_methods: Vec<AuthMethod>,

    // ── MCP servers (from TOML config, applied to every session) ────────
    /// MCP servers defined in the TOML `[[mcp]]` section.
    /// These are merged into every `NewSessionRequest` automatically.
    pub mcp_servers: Vec<McpServerConfig>,
    /// OAuth MCP servers the agent's other profiles declare, shared with the
    /// profile runtime manager (empty without profiles). A client-supplied
    /// server that asks for OAuth is also accepted when one of these declares
    /// it.
    pub shared_oauth_servers: crate::agent::mcp::SharedOAuthServers,

    // ── Execution config ─────────────────────────────────────────
    pub max_steps: Option<usize>,
    pub snapshot_policy: SnapshotPolicy,
    /// Tool approval policy (`ask` / `always_ask` lists and prompt timeout).
    pub permissions: crate::config::Permissions,
    pub max_prompt_bytes: Option<usize>,
    pub execution_timeout_secs: u64,
    pub delegation_wait_policy: DelegationWaitPolicy,
    /// Grouped execution policy: tool output, pruning, compaction, rate limit.
    pub execution_policy: RuntimeExecutionPolicy,
    pub compaction: SessionCompaction,
    pub snapshot_backend: Option<Arc<dyn querymt_agent_services::snapshot::SnapshotBackend>>,
    pub snapshot_gc_config: querymt_agent_services::snapshot::GcConfig,
    pub pending_elicitations: crate::elicitation::PendingElicitationMap,

    // ── Session MCP attachments ───────────────────────────────────
    /// Source of MCP capabilities that should be attached to every session
    /// materialized on this agent node (e.g., mobile in-process MCP peers).
    /// Defaults to a no-op if not configured.
    pub session_mcp_attachment_source: Arc<dyn SessionMcpAttachmentSource>,

    // ── Scheduling & Knowledge (optional) ─────────────────────────
    /// Schedule repository for the scheduler actor.
    pub schedule_repository: Option<Arc<dyn crate::session::repository::ScheduleRepository>>,
    /// Knowledge store for the knowledge tools.
    pub knowledge_store: Option<Arc<dyn crate::knowledge::KnowledgeStore>>,
    /// Per-session todo lists for the `todowrite` / `todoread` tools.
    pub todo_store: Arc<crate::tools::builtins::todo::TodoStore>,
    /// Agent-level slash command registry for prompt expansion and ACP
    /// advertising, used by sessions without a registry of their own. It is
    /// replaceable and shared by every clone of this config, so a reload of
    /// the global command folder reaches all of them.
    pub slash_command_registry: Arc<arc_swap::ArcSwap<crate::slash_commands::SlashCommandRegistry>>,
    /// The slash command discovery configuration, retained so workspace-bound
    /// sessions can re-resolve prompt sources from their bound checkout.
    pub slash_commands_config: Option<crate::config::SlashCommandsConfig>,
    /// Hook command registry for lifecycle policy checks.
    pub hooks: Hooks,
    /// Managed Git worktree workspace service for isolated session creation.
    ///
    /// `None` keeps every session local (existing behavior). When set, new
    /// sessions may request isolated worktree execution and existing sessions
    /// resolve their persisted workspace binding before startup.
    pub workspace_service: Option<Arc<crate::worktree::WorkspaceService>>,
    /// The handle built on this config, as the session layer worktree
    /// operations act through (stopping an idle owner, announcing an
    /// archive). Set once by [`Self::bind_owner_host`]; shared by every
    /// clone of this config. Weak: the handle owns the config.
    pub(crate) owner_host:
        Arc<std::sync::OnceLock<std::sync::Weak<dyn crate::worktree::OwnerHost>>>,
    /// Lazy per-checkout repository knowledge. `None` unless the host enabled
    /// the feature; no root is resolved until a session uses it.
    pub repository_knowledge:
        Option<Arc<crate::knowledge::repository::RepositoryKnowledgeRegistry>>,
    /// This agent's effective automatic delivery settings: the profile's,
    /// with the agent's own override applied. `None` without a registry.
    pub repository_delivery:
        Option<crate::knowledge::repository::settings::RepositoryKnowledgeDeliverySettings>,
    /// Runtime-wide count of the agents that can use both retrieval tools,
    /// shared by every agent built for the runtime.
    pub(crate) repository_retrieval_usable: Arc<std::sync::atomic::AtomicUsize>,
    /// Whether this agent counted itself in `repository_retrieval_usable`
    /// when it was built.
    pub(crate) counted_in_retrieval_usable: bool,
    /// Test seam: the context window `transition_before_llm_call` checks the
    /// prepared request against, in place of the model catalog's figure. The
    /// mock models of run-level tests are not in the catalog, so without it
    /// the prepared request can never be over the window. The field does not
    /// exist outside `cfg(test)` or the `test-support` feature.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) context_window_override: Option<u32>,
    /// Test seam for the request-shape check's layer (b) (see
    /// [`StoredShapeCheck`]). The field does not exist outside `cfg(test)`.
    #[cfg(test)]
    pub(crate) stored_shape_check: StoredShapeCheck,
}

/// Test seam: how layer (b) of the request-shape check behaves.
///
/// Layer (b) repairs a stored history that ends on a compaction summary or a
/// reply, reports it and trips a `debug_assert!` (an internal bug). A test
/// that wants to see the repair without the panic, or to let a bad history
/// reach layer (c), picks another variant.
#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum StoredShapeCheck {
    /// Production behaviour: repair, report, and trip the assertion.
    #[default]
    Asserting,
    /// Repair and report, but do not trip the assertion.
    Observing,
    /// Do nothing, so the history reaches layer (c) unrepaired.
    Off,
}

impl AgentConfig {
    /// Whether layer (b) of the request-shape check runs. (Kept here, not in
    /// `execution/mod.rs`, so no `cfg(test)` line hides its dispatch sites
    /// from `dispatch_coverage_tests`.)
    pub(crate) fn stored_shape_check_runs(&self) -> bool {
        #[cfg(test)]
        return self.stored_shape_check != StoredShapeCheck::Off;
        #[cfg(not(test))]
        true
    }

    /// Whether a repair by layer (b) is an assertion failure: always, except
    /// in a test that observes the repair.
    pub(crate) fn stored_shape_repair_asserts(&self) -> bool {
        #[cfg(test)]
        return self.stored_shape_check != StoredShapeCheck::Observing;
        #[cfg(not(test))]
        true
    }

    /// The context window a prepared request is checked against: the
    /// model's effective window (the provider's report, then the models.dev
    /// figure), or `u32::MAX` when neither is known. (Kept here, not in the
    /// transitions, so no `cfg(test)` line hides the transitions' dispatch
    /// sites from `dispatch_coverage_tests`.)
    pub(crate) fn context_window(
        &self,
        profile: &crate::middleware::ModelProfile,
        provider: &str,
        model: &str,
    ) -> u32 {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(window) = self.context_window_override {
            return window;
        }
        profile
            .context_window(provider, model)
            .map_or(u32::MAX, |window| {
                u32::try_from(window.get()).unwrap_or(u32::MAX)
            })
    }

    /// Create a copy with `middleware_drivers` replaced.
    ///
    /// Used by `AgentBuilder::build()` to swap in the final middleware chain
    /// without manually cloning every field.
    #[doc(hidden)]
    pub fn with_middleware(mut self, drivers: Vec<Arc<dyn Middleware>>) -> Self {
        for driver in &drivers {
            driver.bind_agent(&self.tool_registry, &self.event_sink);
        }
        self.middleware_drivers = drivers;
        self
    }

    /// Creates a `CompositeDriver` from the configured middleware drivers.
    pub fn create_driver(&self) -> CompositeDriver {
        use crate::middleware::{LimitsConfig, LimitsMiddleware};

        let mut drivers: Vec<Arc<dyn Middleware>> = Vec::new();

        // Add LimitsMiddleware if configured
        if let Some(max_steps) = self.max_steps {
            drivers.push(Arc::new(LimitsMiddleware::new(
                LimitsConfig::default().max_steps(max_steps),
            )));
        }

        // Add all user-configured middleware drivers
        for driver in &self.middleware_drivers {
            drivers.push(driver.clone());
        }

        CompositeDriver::new(drivers)
    }

    /// Manual budget pricing configured on the middleware chain, if any.
    /// Snapshotted onto each paid attempt and valued separately from
    /// reported API spend.
    pub fn budget_pricing(&self) -> Option<querymt::providers::ModelPricing> {
        self.create_driver().budget_pricing()
    }

    /// Per-cycle price cap (USD) from the configured middleware, if any.
    /// Enforced before every paid attempt, best effort.
    pub fn budget_cap_usd(&self) -> Option<f64> {
        self.create_driver()
            .limits()
            .and_then(|limits| limits.max_cost_usd)
    }

    /// Returns the session limits from configured middleware.
    pub fn get_session_limits(&self) -> Option<querymt_agent_core::events::SessionLimits> {
        self.create_driver().limits()
    }

    /// Builds delegation metadata for ACP `AgentCapabilities._meta` field.
    pub fn build_delegation_meta(&self) -> Option<serde_json::Map<String, serde_json::Value>> {
        let snapshot = self.roster.as_ref()?.snapshot();
        if snapshot.is_empty() {
            return None;
        }
        let agents: Vec<&crate::delegation::AgentInfo> =
            snapshot.iter().map(|member| member.info()).collect();

        let delegation_value = serde_json::json!({
            "version": "1",
            "available": true,
            "agents": agents.iter().map(|agent| {
                serde_json::json!({
                    "id": agent.id.as_str(),
                    "name": agent.name,
                    "description": agent.description,
                    "capabilities": agent.capabilities,
                })
            }).collect::<Vec<_>>()
        });

        let mut meta = serde_json::Map::new();
        meta.insert("mt.query.agent.delegation".to_string(), delegation_value);
        Some(meta)
    }

    /// Emits an event through the session's ordered stream (auto-classifies as
    /// durable/ephemeral).
    ///
    /// The event is numbered (`session_seq`) synchronously, before this call
    /// returns. Durable events are then persisted in order by the session's
    /// writer and published after they are persisted; ephemeral events publish
    /// immediately unless an earlier durable event is still unpublished.
    pub fn emit_event(&self, session_id: &str, kind: AgentEventKind) {
        self.event_sink.session_stream(session_id).emit(kind);
    }

    /// Best-effort removal of a deleted session's run lease file. The file is
    /// removed only after the lease is acquired, so a live run keeps it.
    pub fn remove_run_lease_file(&self, session_id: &str) {
        if let Some(root) = self.storage.run_lease_root() {
            crate::session::run_lease::RunLeaseRoot::new(root).remove_if_free(session_id);
        }
    }

    /// Publishes an ephemeral event and returns its `session_seq`, so a prompt
    /// response can be held until the event has been delivered.
    pub async fn emit_ephemeral_event(&self, session_id: &str, kind: AgentEventKind) -> i64 {
        self.event_sink
            .session_stream(session_id)
            .emit_ephemeral_seq(kind)
            .await
    }

    /// Persists and publishes a durable event, returning the `DurableEvent`.
    ///
    /// Use this path when caller-side ordering matters (awaited). The event is
    /// ordered with every other event of the session.
    pub async fn emit_event_persisted(
        &self,
        session_id: &str,
        kind: AgentEventKind,
    ) -> crate::session::error::SessionResult<DurableEvent> {
        self.event_sink
            .session_stream(session_id)
            .emit_persisted(kind)
            .await
    }

    /// Subscribes to agent events via the fanout (live stream).
    pub fn subscribe_events(
        &self,
    ) -> tokio::sync::broadcast::Receiver<std::sync::Arc<querymt_agent_core::events::EventEnvelope>>
    {
        self.event_sink.fanout().subscribe()
    }

    /// The roster of members this agent can delegate to, if it is a root.
    pub fn roster(&self) -> Option<&Arc<AgentRoster>> {
        self.roster.as_ref()
    }

    /// Shared handle to the tool registry (cheap `Arc` clone).
    pub fn tool_registry_arc(&self) -> Arc<ToolRegistry> {
        self.tool_registry.clone()
    }

    /// Access the workspace manager actor ref.
    pub fn workspace_manager_actor(&self) -> ActorRef<WorkspaceIndexManagerActor> {
        self.workspace_manager_actor.clone()
    }

    /// Access the pending elicitations map.
    pub fn pending_elicitations(&self) -> crate::elicitation::PendingElicitationMap {
        self.pending_elicitations.clone()
    }

    /// Access the knowledge store, if configured.
    pub fn knowledge_store(&self) -> Option<Arc<dyn crate::knowledge::KnowledgeStore>> {
        self.knowledge_store.clone()
    }

    /// Repository knowledge registry, when the host enabled the feature.
    pub fn repository_knowledge(
        &self,
    ) -> Option<Arc<crate::knowledge::repository::RepositoryKnowledgeRegistry>> {
        self.repository_knowledge.clone()
    }

    /// Effective automatic delivery settings of this agent; `None` when the
    /// host did not enable repository knowledge.
    pub fn repository_delivery(
        &self,
    ) -> Option<&crate::knowledge::repository::settings::RepositoryKnowledgeDeliverySettings> {
        self.repository_delivery.as_ref()
    }

    /// Whether an agent of this runtime other than this one can use both
    /// retrieval tools.
    pub(crate) fn another_agent_has_retrieval_tools(&self) -> bool {
        let count = self
            .repository_retrieval_usable
            .load(std::sync::atomic::Ordering::Relaxed);
        count > usize::from(self.counted_in_retrieval_usable)
    }

    /// Managed worktree workspace service, when configured.
    ///
    /// `None` means every session executes locally (existing behavior).
    pub fn workspace_service(&self) -> Option<Arc<crate::worktree::WorkspaceService>> {
        self.workspace_service.clone()
    }

    /// Record `handle` (built on this config) as the session layer for
    /// worktree operations run by tools. The first binding wins.
    pub(crate) fn bind_owner_host(&self, handle: &Arc<crate::agent::LocalAgentHandle>) {
        let weak: std::sync::Weak<crate::agent::LocalAgentHandle> = Arc::downgrade(handle);
        if self.owner_host.set(weak).is_err() {
            // Clones share the binding: a config bound to one handle and then
            // reused for another would retire worktrees through the wrong one.
            let bound = self.owner_host.get().map(|weak| weak.as_ptr().cast::<()>());
            if bound != Some(Arc::as_ptr(handle).cast::<()>()) {
                log::warn!("owner host already bound to another handle; keeping the first binding");
                debug_assert!(false, "AgentConfig::owner_host bound to two handles");
            }
        }
    }

    /// The session layer for worktree operations, while its handle lives.
    pub(crate) fn owner_host(&self) -> Option<Arc<dyn crate::worktree::OwnerHost>> {
        self.owner_host.get().and_then(std::sync::Weak::upgrade)
    }

    /// Prepares a snapshot configuration if enabled.
    pub fn prepare_snapshot(
        &self,
        cwd: Option<&std::path::Path>,
    ) -> Option<(std::path::PathBuf, SnapshotPolicy)> {
        if self.snapshot_policy == SnapshotPolicy::None {
            return None;
        }
        let root = cwd?.to_path_buf();
        Some((root, self.snapshot_policy))
    }

    /// Checks if a tool is allowed by current configuration.
    pub fn is_tool_allowed(&self, tool: crate::config::ToolRef<'_>) -> bool {
        self.tool_config.allows(tool)
    }

    /// Gets a snapshot of the current tool configuration.
    pub fn tool_config_snapshot(&self) -> ToolConfig {
        self.tool_config.clone()
    }

    /// Access the session provider.
    pub fn provider(&self) -> &Arc<SessionProvider> {
        &self.provider
    }

    /// Gracefully shutdown.
    pub async fn shutdown(&self) {
        // No-op: EventBus observer infrastructure has been removed.
        // EventFanout broadcast subscribers are dropped automatically.
    }

    /// Get LLM config by ID.
    pub async fn get_llm_config(
        &self,
        config_id: i64,
    ) -> Result<Option<crate::session::store::LLMConfig>, agent_client_protocol::Error> {
        self.provider
            .history_store()
            .get_llm_config(config_id)
            .await
            .map_err(|e| agent_client_protocol::Error::internal_error().data(e.to_string()))
    }

    /// Get a session by ID from the store.
    pub async fn get_session(
        &self,
        session_id: &str,
    ) -> Result<Option<crate::session::store::Session>, agent_client_protocol::Error> {
        self.provider
            .history_store()
            .get_session(session_id)
            .await
            .map_err(|e| agent_client_protocol::Error::internal_error().data(e.to_string()))
    }

    /// Collects the tools offered to the model: [`Self::tool_inventory`]'s
    /// `offered` definitions, ordered by name.
    pub fn collect_tools(
        &self,
        provider: &dyn querymt::LLMProvider,
        runtime: Option<&crate::agent::core::SessionRuntime>,
        tool_config_override: Option<&crate::agent::core::ToolConfig>,
        tool_set: &crate::tools::ToolSet,
    ) -> Vec<querymt::chat::Tool> {
        self.collect_bound_tools(provider, runtime, tool_config_override, tool_set)
            .0
    }

    /// [`Self::collect_tools`], with what each offered name is bound to.
    pub(crate) fn collect_bound_tools(
        &self,
        provider: &dyn querymt::LLMProvider,
        runtime: Option<&crate::agent::core::SessionRuntime>,
        tool_config_override: Option<&crate::agent::core::ToolConfig>,
        tool_set: &crate::tools::ToolSet,
    ) -> (Vec<querymt::chat::Tool>, OfferedBindings) {
        let (inventory, bindings) =
            self.bound_tool_inventory(Some(provider), runtime, tool_config_override, tool_set);
        let tools = inventory
            .offered
            .into_iter()
            .map(|offered| offered.tool)
            .collect();
        (tools, bindings)
    }

    /// The one computation of "which tools does this session offer", with
    /// where each tool comes from and why the others are left out. A turn
    /// (through [`Self::collect_tools`]) and `querymt/session/tools` share it.
    ///
    /// `tool_config_override` is the per-session tool configuration captured at the
    /// start of a turn (from `SessionActor.tool_config`). When `Some`, it takes
    /// precedence over the global `AgentConfig.tool_config`, allowing runtime
    /// mutations via `SetAllowedTools` / `SetDeniedTools` / `SetToolPolicy` to
    /// take effect. When `None`, falls back to the global config.
    ///
    /// Sources claim names in the order a call is resolved at dispatch
    /// (`ToolTarget::resolve`, which applies the same policy rules):
    /// built-in, MCP servers in session server order, provider. The offered
    /// definition of a name is the one that runs. A tool of a source the
    /// tool policy excludes is `denied` and claims no name; a tool whose name
    /// is already claimed is `shadowed` (also when it is denied, and also when
    /// the claiming tool is itself denied: dispatch would never reach it);
    /// any other tool claims its name and is offered when the tool config
    /// allows it, else `denied`. Without a provider (one that cannot be built)
    /// no provider tools exist.
    pub fn tool_inventory(
        &self,
        provider: Option<&dyn querymt::LLMProvider>,
        runtime: Option<&crate::agent::core::SessionRuntime>,
        tool_config_override: Option<&crate::agent::core::ToolConfig>,
        tool_set: &crate::tools::ToolSet,
    ) -> ToolInventory {
        self.bound_tool_inventory(provider, runtime, tool_config_override, tool_set)
            .0
    }

    /// [`Self::tool_inventory`], with what each offered name is bound to.
    fn bound_tool_inventory(
        &self,
        provider: Option<&dyn querymt::LLMProvider>,
        runtime: Option<&crate::agent::core::SessionRuntime>,
        tool_config_override: Option<&crate::agent::core::ToolConfig>,
        tool_set: &crate::tools::ToolSet,
    ) -> (ToolInventory, OfferedBindings) {
        use crate::control::tool_inventory::{LeftOutReason, LeftOutTool, ToolSource};
        use querymt::tool_decorator::CallFunctionTool;

        let config = tool_config_override.unwrap_or(&self.tool_config);
        let with_builtin = config.includes_builtin();
        let with_provider = config.includes_provider();

        // One entry per tool name, ordered by name (bytes).
        let mut claimed: HashMap<String, ToolSource> = HashMap::new();
        let mut offered: BTreeMap<String, OfferedTool> = BTreeMap::new();
        let mut left_out: Vec<LeftOutTool> = Vec::new();
        let mut bindings = OfferedBindings::default();
        let mut visit = |tool: querymt::chat::Tool,
                         source: ToolSource,
                         binding: OfferedBinding,
                         source_included: bool,
                         allowed: bool| {
            let name = tool.function.name.clone();
            if let Some(by) = claimed.get(&name) {
                left_out.push(LeftOutTool {
                    name,
                    source,
                    reason: LeftOutReason::Shadowed,
                    shadowed_by: Some(by.clone()),
                });
                return;
            }
            if !source_included {
                left_out.push(LeftOutTool {
                    name,
                    source,
                    reason: LeftOutReason::Denied,
                    shadowed_by: None,
                });
                return;
            }
            claimed.insert(name.clone(), source.clone());
            if allowed {
                bindings.0.insert(name.clone(), binding);
                offered.insert(name, OfferedTool { tool, source });
            } else {
                left_out.push(LeftOutTool {
                    name,
                    source,
                    reason: LeftOutReason::Denied,
                    shadowed_by: None,
                });
            }
        };

        // Built-in tools are matched by bare name.
        for tool in tool_set.definitions() {
            let allowed = config.allows(ToolRef::builtin(&tool.function.name));
            visit(
                tool,
                ToolSource::builtin(),
                OfferedBinding::Other,
                with_builtin,
                allowed,
            );
        }

        // MCP tools, server by server in session order (the snapshot order,
        // so it does not depend on when a server connected), are matched with
        // their serving server. One snapshot is loaded, so everything is from
        // the same generation. The policy was already chosen with MCP in mind
        // in builder_from_config.
        if let Some(runtime) = runtime {
            let snapshot = runtime.mcp_tool_state.load();
            for server in &snapshot.servers {
                for adapter in &server.tools {
                    let tool = adapter.descriptor();
                    let allowed = config.allows(ToolRef::mcp(&server.name, &tool.function.name));
                    // An attached server is offered under any policy (D14).
                    let included = config.includes_mcp_server(&server.name);
                    visit(
                        tool,
                        ToolSource::mcp(&server.name),
                        OfferedBinding::Mcp(Arc::clone(adapter)),
                        included,
                        allowed,
                    );
                }
            }
        }

        // Provider tools are matched by bare name.
        if let Some(provider_tools) = provider.and_then(|provider| provider.tools()) {
            for tool in provider_tools.iter().cloned::<querymt::chat::Tool>() {
                let allowed = config.allows(ToolRef::builtin(&tool.function.name));
                visit(
                    tool,
                    ToolSource::provider(),
                    OfferedBinding::Other,
                    with_provider,
                    allowed,
                );
            }
        }

        (
            ToolInventory {
                offered: offered.into_values().collect(),
                left_out,
            },
            bindings,
        )
    }

    pub fn execution_config_snapshot(&self) -> SessionExecutionConfig {
        SessionExecutionConfig {
            max_steps: self.max_steps,
            max_prompt_bytes: self.max_prompt_bytes,
            execution_timeout_secs: self.execution_timeout_secs,
            snapshot_policy: self.snapshot_policy.to_string(),
            tool_output_config: self.execution_policy.tool_output.clone(),
            pruning_config: self.execution_policy.pruning.clone(),
            compaction_config: self.execution_policy.compaction.clone(),
            rate_limit_config: self.execution_policy.rate_limit.clone(),
        }
    }

    pub async fn invalidate_provider_cache(&self) {
        self.provider.clear_provider_cache().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::agent_config_builder::AgentConfigBuilder;
    use crate::agent::core::ToolPolicy;
    use crate::session::sqlite_storage::SqliteStorage;
    use crate::test_utils::helpers::empty_plugin_registry;
    use querymt::LLMParams;
    use std::sync::Arc;

    async fn make_config() -> (Arc<AgentConfig>, tempfile::TempDir) {
        let (registry, temp_dir) = empty_plugin_registry().unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let llm = LLMParams::new().provider("mock").model("mock-model");
        let config = Arc::new(AgentConfigBuilder::new(Arc::new(registry), storage, llm).build());
        (config, temp_dir)
    }

    fn chat_tool(name: &str, description: &str) -> querymt::chat::Tool {
        querymt::chat::Tool {
            tool_type: "function".to_string(),
            function: querymt::chat::FunctionTool {
                name: name.to_string(),
                description: description.to_string(),
                parameters: serde_json::json!({"type": "object"}),
                strict: None,
            },
        }
    }

    /// The tool list `config` offers for one request, with `provider_tools`
    /// declared by the provider.
    fn offered_tools(
        config: &AgentConfig,
        runtime: &crate::agent::core::SessionRuntime,
        provider_tools: Vec<querymt::chat::Tool>,
    ) -> Vec<querymt::chat::Tool> {
        let provider: Arc<dyn querymt::LLMProvider> =
            Arc::new(crate::test_utils::SharedLlmProvider::new(
                crate::test_utils::MockLlmProvider::new(),
                provider_tools,
            ));
        let tool_set = crate::tools::ToolSet::new(
            Arc::clone(&config.tool_registry),
            crate::tools::ToolRegistry::new(),
        );
        config.collect_tools(provider.as_ref(), Some(runtime), None, &tool_set)
    }

    fn names_of(tools: &[querymt::chat::Tool]) -> Vec<&str> {
        tools
            .iter()
            .map(|tool| tool.function.name.as_str())
            .collect()
    }

    fn description_of<'a>(tools: &'a [querymt::chat::Tool], name: &str) -> &'a str {
        let mut matching = tools.iter().filter(|tool| tool.function.name == name);
        let tool = matching.next().expect("tool is offered");
        assert!(matching.next().is_none(), "`{name}` is offered once");
        &tool.function.description
    }

    /// "MCP server refresh keeps the order": a real `replace_server` refresh
    /// that reports the same tools in another order (it re-appends that
    /// server's tools) leaves the offered list, byte for byte, unchanged.
    #[tokio::test]
    async fn request_tool_list_is_ordered_by_name_and_survives_an_mcp_refresh() {
        use crate::test_utils::mcp_harness::{HarnessOptions, McpHarness};

        let (config, _td) = make_config().await;
        let harness = McpHarness::start(HarnessOptions::default()).await;
        let state = crate::agent::core::McpToolState::empty();
        let runtime = crate::agent::core::SessionRuntime::new(None, HashMap::new(), state.clone());
        let provider_tools = || {
            vec![
                chat_tool("zeta_provider", ""),
                chat_tool("alpha_provider", ""),
            ]
        };
        let mut adapters: Vec<_> = harness.adapters.values().cloned().collect();
        let server_name = adapters[0].server_name().to_string();

        state.replace_server(&server_name, Some(&adapters), None);
        let before = offered_tools(&config, &runtime, provider_tools());
        let before_names = names_of(&before);
        let mut sorted = before_names.clone();
        sorted.sort_unstable();
        assert_eq!(before_names, sorted, "ordered by name");
        assert!(before_names.contains(&"echo"), "MCP tools are offered");
        assert!(
            before_names.contains(&"shell"),
            "built-in tools are offered"
        );

        adapters.reverse();
        state.replace_server(&server_name, Some(&adapters), None);
        let after = offered_tools(&config, &runtime, provider_tools());

        assert_eq!(
            serde_json::to_vec(&after).unwrap(),
            serde_json::to_vec(&before).unwrap()
        );
    }

    /// A name is offered once, and the definition offered is the one a call
    /// resolves to at dispatch: built-in, then MCP, then provider.
    #[tokio::test]
    async fn request_tool_list_offers_each_name_once_in_dispatch_precedence() {
        use crate::test_utils::mcp_harness::{HarnessOptions, McpHarness};
        let (config, _td) = make_config().await;
        let builtin = config
            .tool_registry
            .definition("shell")
            .expect("shell is built in")
            .function
            .description;
        let harness = McpHarness::start(HarnessOptions {
            tools: vec!["shell", "clash"],
            ..HarnessOptions::default()
        })
        .await;
        let state = crate::agent::core::McpToolState::new(vec![
            harness.adapter("shell"),
            harness.adapter("clash"),
        ]);
        let runtime = crate::agent::core::SessionRuntime::new(None, HashMap::new(), state);

        let tools = offered_tools(
            &config,
            &runtime,
            vec![
                chat_tool("shell", "provider shell"),
                chat_tool("clash", "provider clash"),
                chat_tool("only_provider", "provider"),
            ],
        );

        assert_eq!(description_of(&tools, "shell"), builtin);
        assert_eq!(description_of(&tools, "clash"), "harness tool");
        assert_eq!(description_of(&tools, "only_provider"), "provider");
    }

    /// A denied tool is not replaced by a lower-precedence tool of the same
    /// name: dispatch would never reach it.
    #[tokio::test]
    async fn denied_tool_does_not_let_a_same_named_provider_tool_through() {
        let (registry, _td) = empty_plugin_registry().unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let llm = LLMParams::new().provider("mock").model("mock-model");
        let config = AgentConfigBuilder::new(Arc::new(registry), storage, llm)
            .with_denied_tools(["shell".parse().unwrap()])
            .build();
        let runtime = crate::agent::core::SessionRuntime::new(
            None,
            HashMap::new(),
            crate::agent::core::McpToolState::empty(),
        );

        let tools = offered_tools(&config, &runtime, vec![chat_tool("shell", "provider")]);

        assert!(!names_of(&tools).contains(&"shell"));
    }

    #[tokio::test]
    async fn is_tool_allowed_defaults_all_allowed() {
        let (config, _td) = make_config().await;
        assert!(config.is_tool_allowed(ToolRef::builtin("shell")));
        assert!(config.is_tool_allowed(ToolRef::builtin("read_tool")));
        assert!(config.is_tool_allowed(ToolRef::builtin("unknown_tool")));
    }

    #[tokio::test]
    async fn is_tool_allowed_with_denylist() {
        let (registry, _temp_dir) = empty_plugin_registry().unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let llm = LLMParams::new().provider("mock").model("mock");
        let config = Arc::new(
            AgentConfigBuilder::new(Arc::new(registry), storage, llm)
                .with_denied_tools(["shell".parse().unwrap()])
                .build(),
        );
        assert!(!config.is_tool_allowed(ToolRef::builtin("shell")));
        assert!(config.is_tool_allowed(ToolRef::builtin("read_tool")));
    }

    #[tokio::test]
    async fn is_tool_allowed_with_allowlist() {
        let (registry, _temp_dir) = empty_plugin_registry().unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let llm = LLMParams::new().provider("mock").model("mock");
        let config = Arc::new(
            AgentConfigBuilder::new(Arc::new(registry), storage, llm)
                .with_allowed_tools(["read_tool".parse().unwrap(), "shell".parse().unwrap()])
                .build(),
        );
        assert!(config.is_tool_allowed(ToolRef::builtin("read_tool")));
        assert!(config.is_tool_allowed(ToolRef::builtin("shell")));
        assert!(!config.is_tool_allowed(ToolRef::builtin("delete_file")));
    }

    #[tokio::test]
    async fn tool_config_snapshot_returns_current_config() {
        let (config, _td) = make_config().await;
        let snapshot = config.tool_config_snapshot();
        // Default ToolPolicy is BuiltInAndProvider (see #[default] in core.rs)
        assert_eq!(snapshot.policy, ToolPolicy::BuiltInAndProvider);
    }

    #[tokio::test]
    async fn event_sink_returns_shared_instance() {
        let (config, _td) = make_config().await;
        // Verify event_sink is accessible and returns consistent fanout
        let _rx = config.subscribe_events();
    }

    #[tokio::test]
    async fn subscribe_events_returns_receiver() {
        let (config, _td) = make_config().await;
        let _rx = config.subscribe_events();
    }

    #[tokio::test]
    async fn agent_without_roster_has_none() {
        let (config, _td) = make_config().await;
        assert!(config.roster().is_none());
    }

    #[tokio::test]
    async fn build_delegation_meta_empty_registry_returns_none() {
        let (config, _td) = make_config().await;
        let meta = config.build_delegation_meta();
        assert!(meta.is_none());
    }

    #[tokio::test]
    async fn execution_config_snapshot_has_defaults() {
        let (config, _td) = make_config().await;
        let snapshot = config.execution_config_snapshot();
        assert_eq!(snapshot.execution_timeout_secs, 300);
        assert!(snapshot.max_steps.is_none());
    }

    #[tokio::test]
    async fn create_driver_with_no_steps() {
        let (config, _td) = make_config().await;
        let _driver = config.create_driver();
    }

    #[tokio::test]
    async fn create_driver_with_max_steps() {
        let (registry, _temp_dir) = empty_plugin_registry().unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let llm = LLMParams::new().provider("mock").model("mock");
        let config = Arc::new(
            AgentConfigBuilder::new(Arc::new(registry), storage, llm)
                .with_max_steps(100)
                .build(),
        );
        let _driver = config.create_driver();
        let limits = config.get_session_limits();
        assert!(limits.is_some());
    }

    #[tokio::test]
    async fn prepare_snapshot_no_cwd_returns_none() {
        let (config, _td) = make_config().await;
        let result = config.prepare_snapshot(None);
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn prepare_snapshot_policy_none_returns_none_even_with_cwd() {
        let (config, _td) = make_config().await;
        let result = config.prepare_snapshot(Some(std::path::Path::new("/tmp")));
        // Default policy is None
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn workspace_manager_actor_returns_ref() {
        let (config, _td) = make_config().await;
        let _actor = config.workspace_manager_actor();
    }

    /// Probe for "Replay matches live order": a tool-call start and end
    /// emitted back to back must be journaled start-before-end.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn back_to_back_tool_events_keep_production_order_in_journal() {
        const PAIRS: usize = 50;
        let (config, _td) = make_config().await;

        for i in 0..PAIRS {
            let tool_call_id = format!("tc-{i}");
            config.emit_event(
                "s-probe",
                AgentEventKind::ToolCallStart {
                    tool_call_id: tool_call_id.clone(),
                    tool_name: "shell".into(),
                    arguments: "{}".into(),
                },
            );
            config.emit_event(
                "s-probe",
                AgentEventKind::ToolCallEnd {
                    tool_call_id,
                    tool_name: "shell".into(),
                    is_error: false,
                    result: "ok".into(),
                },
            );
        }

        let journal = config.event_sink.journal().clone();
        let events = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let events = journal
                    .load_session_stream("s-probe", None, None)
                    .await
                    .expect("load journal");
                if events.len() >= PAIRS * 2 {
                    break events;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("all durable events persisted");

        let ids: Vec<String> = events
            .iter()
            .map(|event| match &event.kind {
                AgentEventKind::ToolCallStart { tool_call_id, .. } => {
                    format!("start:{tool_call_id}")
                }
                AgentEventKind::ToolCallEnd { tool_call_id, .. } => format!("end:{tool_call_id}"),
                other => panic!("unexpected event {other:?}"),
            })
            .collect();
        let expected: Vec<String> = (0..PAIRS)
            .flat_map(|i| [format!("start:tc-{i}"), format!("end:tc-{i}")])
            .collect();
        assert_eq!(
            ids, expected,
            "journal replay order must equal production order"
        );
    }

    #[tokio::test]
    async fn pending_elicitations_returns_map() {
        let (config, _td) = make_config().await;
        let map = config.pending_elicitations();
        let locked = map.try_lock().unwrap();
        assert!(locked.is_empty());
    }

    // ── Tool inventory ─────────────────────────────────────────────────

    mod inventory {
        use super::*;
        use crate::control::tool_inventory::{LeftOutReason, LeftOutTool, ToolSource};
        use crate::test_utils::mcp_harness::{HarnessOptions, McpHarness};

        async fn server(name: &'static str, tools: Vec<&'static str>) -> McpHarness {
            McpHarness::start(HarnessOptions {
                tools,
                server_name: name,
                ..Default::default()
            })
            .await
        }

        /// A runtime whose tool state has `servers` published in this order.
        fn runtime_with(
            servers: &[(&str, &McpHarness)],
        ) -> Arc<crate::agent::core::SessionRuntime> {
            let state = crate::agent::core::McpToolState::empty();
            let order: Vec<String> = servers.iter().map(|(name, _)| name.to_string()).collect();
            state.set_server_order(&order);
            for (name, harness) in servers {
                state.publish_server(
                    crate::agent::core::ServerPublication {
                        server: name.to_string(),
                        tools: harness.adapters.values().cloned().collect(),
                        skills: None,
                        skill_peer: None,
                        oauth: false,
                    },
                    None,
                );
            }
            crate::agent::core::SessionRuntime::new(None, HashMap::new(), state)
        }

        fn inventory(
            config: &AgentConfig,
            runtime: &crate::agent::core::SessionRuntime,
            tool_config: Option<&crate::agent::core::ToolConfig>,
        ) -> ToolInventory {
            let provider: Arc<dyn querymt::LLMProvider> =
                Arc::new(crate::test_utils::SharedLlmProvider::new(
                    crate::test_utils::MockLlmProvider::new(),
                    Vec::new(),
                ));
            let tool_set = crate::tools::ToolSet::new(
                Arc::clone(&config.tool_registry),
                crate::tools::ToolRegistry::new(),
            );
            config.tool_inventory(
                Some(provider.as_ref()),
                Some(runtime),
                tool_config,
                &tool_set,
            )
        }

        fn offered_source<'a>(inventory: &'a ToolInventory, name: &str) -> Option<&'a ToolSource> {
            inventory
                .offered
                .iter()
                .find(|offered| offered.tool.function.name == name)
                .map(|offered| &offered.source)
        }

        fn left_out<'a>(inventory: &'a ToolInventory, name: &str, server: &str) -> &'a LeftOutTool {
            inventory
                .left_out
                .iter()
                .find(|tool| tool.name == name && tool.source == ToolSource::mcp(server))
                .unwrap_or_else(|| panic!("`{name}` of `{server}` is left out"))
        }

        fn deny(specs: &[&str]) -> crate::agent::core::ToolConfig {
            crate::agent::core::ToolConfig {
                deny: specs.iter().map(|spec| spec.parse().unwrap()).collect(),
                ..Default::default()
            }
        }

        #[tokio::test]
        async fn built_in_and_mcp_tools_are_listed() {
            let (config, _td) = make_config().await;
            let docs = server("docs", vec!["search"]).await;
            let runtime = runtime_with(&[("docs", &docs)]);

            let inventory = inventory(&config, &runtime, None);

            assert_eq!(
                offered_source(&inventory, "read_tool"),
                Some(&ToolSource::builtin())
            );
            assert_eq!(
                offered_source(&inventory, "search"),
                Some(&ToolSource::mcp("docs"))
            );
            assert!(inventory.left_out.is_empty());
            // `collect_tools` is the offered side of the same computation.
            let offered: Vec<_> = inventory
                .offered
                .iter()
                .map(|offered| offered.tool.function.name.clone())
                .collect();
            let collected = offered_tools(&config, &runtime, Vec::new());
            assert_eq!(names_of(&collected), offered);
        }

        #[tokio::test]
        async fn denied_mcp_tool() {
            let (config, _td) = make_config().await;
            let docs = server("docs", vec!["delete", "search"]).await;
            let runtime = runtime_with(&[("docs", &docs)]);

            let inventory = inventory(&config, &runtime, Some(&deny(&["docs.delete"])));

            let left = left_out(&inventory, "delete", "docs");
            assert_eq!(left.reason, LeftOutReason::Denied);
            assert_eq!(left.shadowed_by, None);
            assert!(offered_source(&inventory, "delete").is_none());
            assert!(offered_source(&inventory, "search").is_some());
        }

        #[tokio::test]
        async fn shadowed_mcp_tool() {
            let (config, _td) = make_config().await;
            let fs = server("fs", vec!["read_tool"]).await;
            let runtime = runtime_with(&[("fs", &fs)]);

            let inventory = inventory(&config, &runtime, None);

            let left = left_out(&inventory, "read_tool", "fs");
            assert_eq!(left.reason, LeftOutReason::Shadowed);
            assert_eq!(left.shadowed_by, Some(ToolSource::builtin()));
            assert_eq!(
                offered_source(&inventory, "read_tool"),
                Some(&ToolSource::builtin())
            );
        }

        #[tokio::test]
        async fn mcp_tools_excluded_by_tool_policy() {
            let (config, _td) = make_config().await;
            let docs = server("docs", vec!["search", "fetch"]).await;
            let runtime = runtime_with(&[("docs", &docs)]);
            let built_in_only = crate::agent::core::ToolConfig {
                policy: ToolPolicy::BuiltInOnly,
                ..Default::default()
            };

            let inventory = inventory(&config, &runtime, Some(&built_in_only));

            for name in ["search", "fetch"] {
                let left = left_out(&inventory, name, "docs");
                assert_eq!(left.reason, LeftOutReason::Denied, "{name}");
                assert!(offered_source(&inventory, name).is_none());
            }
            assert!(offered_source(&inventory, "read_tool").is_some());
        }

        /// An attached server is offered under a built-in-only policy and an
        /// allow list without MCP entries; its denied tool is left out (D14).
        #[tokio::test]
        async fn attached_server_past_allow_list_and_policy() {
            let (config, _td) = make_config().await;
            let docs = server("docs", vec!["search", "delete"]).await;
            let runtime = runtime_with(&[("docs", &docs)]);
            let mut restricted = crate::agent::core::ToolConfig {
                policy: ToolPolicy::BuiltInOnly,
                allow: Some(["read_tool".parse().unwrap()].into_iter().collect()),
                deny: ["docs.delete".parse().unwrap()].into_iter().collect(),
                ..Default::default()
            };

            // Not attached: everything of `docs` is left out.
            let inventory = inventory(&config, &runtime, Some(&restricted));
            assert!(offered_source(&inventory, "search").is_none());
            assert_eq!(
                left_out(&inventory, "search", "docs").reason,
                LeftOutReason::Denied
            );

            restricted.attached = ["docs".to_string()].into_iter().collect();
            let inventory = inventory_of(&config, &runtime, &restricted);
            assert_eq!(
                offered_source(&inventory, "search"),
                Some(&ToolSource::mcp("docs"))
            );
            assert_eq!(
                left_out(&inventory, "delete", "docs").reason,
                LeftOutReason::Denied
            );
            // The allow list still limits the built-ins.
            assert!(offered_source(&inventory, "shell").is_none());
            assert!(offered_source(&inventory, "read_tool").is_some());
        }

        fn inventory_of(
            config: &AgentConfig,
            runtime: &crate::agent::core::SessionRuntime,
            tool_config: &crate::agent::core::ToolConfig,
        ) -> ToolInventory {
            inventory(config, runtime, Some(tool_config))
        }

        #[tokio::test]
        async fn denied_built_in_still_shadows() {
            let (config, _td) = make_config().await;
            let docs = server("docs", vec!["shell"]).await;
            let runtime = runtime_with(&[("docs", &docs)]);

            let inventory = inventory(&config, &runtime, Some(&deny(&["shell"])));

            let built_in = inventory
                .left_out
                .iter()
                .find(|tool| tool.name == "shell" && tool.source == ToolSource::builtin())
                .expect("the built-in is left out");
            assert_eq!(built_in.reason, LeftOutReason::Denied);
            let left = left_out(&inventory, "shell", "docs");
            assert_eq!(left.reason, LeftOutReason::Shadowed);
            assert_eq!(left.shadowed_by, Some(ToolSource::builtin()));
            assert!(offered_source(&inventory, "shell").is_none());
        }

        #[tokio::test]
        async fn two_mcp_servers_with_the_same_tool_name() {
            let (config, _td) = make_config().await;
            let fs = server("fs", vec!["search"]).await;
            let docs = server("docs", vec!["search"]).await;
            let runtime = runtime_with(&[("fs", &fs), ("docs", &docs)]);

            let inventory = inventory(&config, &runtime, None);

            assert_eq!(
                offered_source(&inventory, "search"),
                Some(&ToolSource::mcp("fs"))
            );
            let left = left_out(&inventory, "search", "docs");
            assert_eq!(left.reason, LeftOutReason::Shadowed);
            assert_eq!(left.shadowed_by, Some(ToolSource::mcp("fs")));
        }

        #[tokio::test]
        async fn same_precedence_after_a_server_was_attached_later() {
            let (config, _td) = make_config().await;
            let a = server("a", vec!["search"]).await;
            let b = server("b", vec!["search"]).await;
            let state = crate::agent::core::McpToolState::empty();
            state.set_server_order(&["a".to_string(), "b".to_string()]);
            let publish = |name: &str, harness: &McpHarness| {
                state.publish_server(
                    crate::agent::core::ServerPublication {
                        server: name.to_string(),
                        tools: harness.adapters.values().cloned().collect(),
                        skills: None,
                        skill_peer: None,
                        oauth: false,
                    },
                    None,
                );
            };
            // `b` was connected first, `a` was added through a resume later.
            publish("b", &b);
            publish("a", &a);
            let runtime =
                crate::agent::core::SessionRuntime::new(None, HashMap::new(), state.clone());

            let inventory = inventory(&config, &runtime, None);

            assert_eq!(
                offered_source(&inventory, "search"),
                Some(&ToolSource::mcp("a"))
            );
            let left = left_out(&inventory, "search", "b");
            assert_eq!(left.reason, LeftOutReason::Shadowed);
            assert_eq!(left.shadowed_by, Some(ToolSource::mcp("a")));
        }
    }
}
