//! Core agent structures and basic implementations

use crate::acp::protocol::{ClientCapabilities, Implementation, ProtocolVersion};
use arc_swap::ArcSwap;
use parking_lot::Mutex as ParkingMutex;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::OnceCell;

pub use querymt_agent_core::agent_mode::AgentMode;

/// Client state for protocol compliance.
#[derive(Clone)]
pub struct ClientState {
    pub protocol_version: ProtocolVersion,
    pub client_capabilities: ClientCapabilities,
    pub client_info: Option<Implementation>,
    pub authenticated: bool,
}

/// Immutable snapshot of MCP tool state.
///
/// Contains the tool adapter map, tool definitions, and a change-detection hash.
/// Published atomically via [`McpToolState`]'s `ArcSwap` so readers get a
/// consistent, lock-free view while writers (rare `tools/list_changed`
/// notifications) simply swap in a new snapshot.
#[derive(Clone, Default)]
pub struct McpToolSnapshot {
    /// The winning adapter of every offered tool name, derived from
    /// [`servers`](Self::servers): the first server in session order that
    /// provides a name wins.
    pub tools: HashMap<String, Arc<querymt::mcp::adapter::McpToolAdapter>>,
    /// Definitions of `tools`, in session server order.
    pub tool_defs: Vec<querymt::chat::Tool>,
    /// The tools each connected server provides, in session server order,
    /// including names another server hides.
    pub servers: Vec<ServerTools>,
    /// The session's server order (effective server list, then anything else
    /// such as preconnected peers). Fixes `servers` order and so which server
    /// wins a duplicate tool name, whatever order the servers connected in.
    pub server_order: Vec<String>,
    /// Hash of the currently available tool set used for change detection.
    /// `None` signals that the next turn should unconditionally re-emit a
    /// `ToolsAvailable` event.
    pub tools_hash: Option<querymt_agent_core::hash::RapidHash>,
    /// Skills published by this session's eligible MCP servers (MCP Skills
    /// extension). Updated together with the tools so one snapshot is always
    /// consistent.
    pub skills: Vec<Arc<crate::skills::mcp::McpSkill>>,
    /// Peers of the servers that can publish skills, including those that
    /// currently list none; refresh-on-miss needs them to ask again.
    pub skill_servers: HashMap<String, rmcp::service::Peer<rmcp::RoleClient>>,
}

/// The tools one MCP server provides (see [`McpToolSnapshot::servers`]).
#[derive(Clone)]
pub struct ServerTools {
    pub name: String,
    pub tools: Vec<Arc<querymt::mcp::adapter::McpToolAdapter>>,
}

impl McpToolSnapshot {
    /// Position of `server` in the session order; unknown servers sort last.
    fn rank(&self, server: &str) -> usize {
        self.server_order
            .iter()
            .position(|name| name == server)
            .unwrap_or(usize::MAX)
    }

    /// Set `server`'s tools: replace its entry in place, or insert it at its
    /// place in the session order.
    fn set_server_tools(
        &mut self,
        server: &str,
        tools: Vec<Arc<querymt::mcp::adapter::McpToolAdapter>>,
    ) {
        if let Some(entry) = self.servers.iter_mut().find(|entry| entry.name == server) {
            entry.tools = tools;
            return;
        }
        let rank = self.rank(server);
        let at = self
            .servers
            .iter()
            .position(|entry| self.rank(&entry.name) > rank)
            .unwrap_or(self.servers.len());
        self.servers.insert(
            at,
            ServerTools {
                name: server.to_string(),
                tools,
            },
        );
    }

    /// Derive `tools` and `tool_defs` from `servers`: the first server in
    /// order that provides a name wins. The tools hash is reset.
    fn derive(&mut self) {
        use querymt::tool_decorator::CallFunctionTool;
        let mut tools = HashMap::new();
        let mut tool_defs = Vec::new();
        for entry in &self.servers {
            for adapter in &entry.tools {
                let def = adapter.descriptor();
                if tools.contains_key(&def.function.name) {
                    continue;
                }
                tools.insert(def.function.name.clone(), Arc::clone(adapter));
                tool_defs.push(def);
            }
        }
        self.tools = tools;
        self.tool_defs = tool_defs;
        self.tools_hash = None;
    }

    /// The tools `server` provides, including names another server hides.
    pub fn server_tools(
        &self,
        server: &str,
    ) -> Option<&[Arc<querymt::mcp::adapter::McpToolAdapter>]> {
        self.servers
            .iter()
            .find(|entry| entry.name == server)
            .map(|entry| entry.tools.as_slice())
    }
}

/// A connection that has not been published to a [`McpToolState`] yet.
///
/// While it lives, a `tools/list_changed` notification of its server marks it
/// stale instead of touching the tool state. Dropping it (connection failed
/// or abandoned) forgets the server.
pub struct PendingConnection {
    server: String,
    stale: Arc<std::sync::atomic::AtomicBool>,
    registry: PendingRegistry,
}

type PendingRegistry = Arc<ParkingMutex<HashMap<String, Arc<std::sync::atomic::AtomicBool>>>>;

impl PendingConnection {
    /// Whether the server announced a changed tool list before publication.
    pub fn is_stale(&self) -> bool {
        self.stale.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Clear the stale flag before listing the tools again.
    pub fn clear_stale(&self) {
        self.stale.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for PendingConnection {
    fn drop(&mut self) {
        let mut registry = self.registry.lock();
        if registry
            .get(&self.server)
            .is_some_and(|flag| Arc::ptr_eq(flag, &self.stale))
        {
            registry.remove(&self.server);
        }
    }
}

/// Everything one connected server contributes to the session, applied at
/// once by [`McpToolState::publish_server`].
pub struct ServerPublication {
    pub server: String,
    pub tools: Vec<Arc<querymt::mcp::adapter::McpToolAdapter>>,
    /// `None` keeps the server's current skills (discovery failed or the
    /// server is not eligible).
    pub skills: Option<Vec<Arc<crate::skills::mcp::McpSkill>>>,
    /// Set when the server is eligible to publish skills, so refresh-on-miss
    /// can ask it again.
    pub skill_peer: Option<rmcp::service::Peer<rmcp::RoleClient>>,
    /// OAuth was really applied to this connection.
    pub oauth: bool,
}

/// Shared, live MCP tool state for a session.
///
/// Wraps an `ArcSwap<McpToolSnapshot>` so that reads (every LLM turn) are
/// lock-free and writes (`tools/list_changed` notifications, hash updates)
/// atomically replace the entire snapshot — no multi-lock consistency issue.
pub struct McpToolState {
    snapshot: ArcSwap<McpToolSnapshot>,
    /// Servers skipped while connecting (login needed, or authorization could
    /// not be checked). Set once by `build_mcp_state`.
    skipped: ParkingMutex<Vec<SkippedMcpServer>>,
    /// Servers connected with OAuth applied (matched an agent-config OAuth
    /// server). Only these can need a login later.
    oauth_servers: ParkingMutex<HashSet<String>>,
    /// Connections not published yet, with their stale flag.
    pending: PendingRegistry,
}

pub use crate::control::notifications::SkippedMcpServer;

impl McpToolState {
    pub fn new(
        tools: HashMap<String, Arc<querymt::mcp::adapter::McpToolAdapter>>,
        tool_defs: Vec<querymt::chat::Tool>,
    ) -> Arc<Self> {
        // Group the given tools per server, in definition order.
        let mut servers: Vec<ServerTools> = Vec::new();
        let mut ordered: Vec<&Arc<querymt::mcp::adapter::McpToolAdapter>> = tool_defs
            .iter()
            .filter_map(|def| tools.get(&def.function.name))
            .collect();
        let mut rest: Vec<(&String, &Arc<querymt::mcp::adapter::McpToolAdapter>)> = tools
            .iter()
            .filter(|(name, _)| !tool_defs.iter().any(|def| &def.function.name == *name))
            .collect();
        rest.sort_by(|a, b| a.0.cmp(b.0));
        ordered.extend(rest.into_iter().map(|(_, adapter)| adapter));
        for adapter in ordered {
            let server = adapter.server_name().to_string();
            match servers.iter_mut().find(|entry| entry.name == server) {
                Some(entry) => entry.tools.push(Arc::clone(adapter)),
                None => servers.push(ServerTools {
                    name: server,
                    tools: vec![Arc::clone(adapter)],
                }),
            }
        }
        let server_order = servers.iter().map(|entry| entry.name.clone()).collect();
        Arc::new(Self {
            snapshot: ArcSwap::from_pointee(McpToolSnapshot {
                tools,
                tool_defs,
                servers,
                server_order,
                tools_hash: None,
                skills: Vec::new(),
                skill_servers: HashMap::new(),
            }),
            skipped: ParkingMutex::new(Vec::new()),
            oauth_servers: ParkingMutex::new(HashSet::new()),
            pending: Arc::new(ParkingMutex::new(HashMap::new())),
        })
    }

    /// Record the servers skipped while connecting.
    pub fn set_skipped_servers(&self, skipped: Vec<SkippedMcpServer>) {
        *self.skipped.lock() = skipped;
    }

    /// Record that one server is skipped, replacing its earlier entry.
    pub fn set_skipped_server(&self, skipped: SkippedMcpServer) {
        let mut list = self.skipped.lock();
        match list
            .iter_mut()
            .find(|s| s.server_name == skipped.server_name)
        {
            Some(entry) => *entry = skipped,
            None => list.push(skipped),
        }
    }

    /// Forget that `server` was skipped.
    pub fn clear_skipped_server(&self, server: &str) {
        self.skipped.lock().retain(|s| s.server_name != server);
    }

    /// Start tracking a connection of `server` that is not published yet. A
    /// `tools/list_changed` of the server then marks it stale (see
    /// [`Self::mark_stale_if_pending`]) instead of publishing it.
    pub fn begin_connect(&self, server: &str) -> PendingConnection {
        let stale = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.pending
            .lock()
            .insert(server.to_string(), Arc::clone(&stale));
        PendingConnection {
            server: server.to_string(),
            stale,
            registry: Arc::clone(&self.pending),
        }
    }

    /// Whether `server` has an unpublished connection; if so, it is marked
    /// stale and the caller must not touch the tool state.
    pub fn mark_stale_if_pending(&self, server: &str) -> bool {
        match self.pending.lock().get(server) {
            Some(flag) => {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    /// Publish a connected server: its tools in session order, its skills and
    /// skill peer, its OAuth mark, and no skipped entry any more. One
    /// snapshot swap, so readers see the server whole or not at all.
    ///
    /// With a `pending` connection, a stale one is not published and `false`
    /// is returned: list the tools again (after `clear_stale`) and retry. The
    /// stale check and the publication are one step against the notification
    /// handler, so no announced change is lost.
    pub fn publish_server(
        &self,
        publication: ServerPublication,
        pending: Option<&PendingConnection>,
    ) -> bool {
        let mut registry = self.pending.lock();
        if let Some(pending) = pending {
            if pending.is_stale() {
                return false;
            }
            if registry
                .get(&pending.server)
                .is_some_and(|flag| Arc::ptr_eq(flag, &pending.stale))
            {
                registry.remove(&pending.server);
            }
        }
        let ServerPublication {
            server,
            tools,
            skills,
            skill_peer,
            oauth,
        } = publication;
        if oauth {
            self.mark_oauth_server(&server);
        }
        self.clear_skipped_server(&server);
        self.rcu(|current| {
            let mut next = current.clone();
            next.set_server_tools(&server, tools.clone());
            next.derive();
            if let Some(skills) = &skills {
                next.skills.retain(|s| s.server_name != server);
                next.skills.extend(skills.iter().cloned());
            }
            if let Some(peer) = &skill_peer {
                next.skill_servers.insert(server.clone(), peer.clone());
            }
            next
        });
        true
    }

    /// Drop everything of `server`: its tools, skills, skill peer, OAuth
    /// mark and skipped entry. A name it hid goes back to the next server
    /// that provides it.
    pub fn remove_server(&self, server: &str) {
        self.oauth_servers.lock().remove(server);
        self.clear_skipped_server(server);
        self.rcu(|current| {
            let mut next = current.clone();
            next.servers.retain(|entry| entry.name != server);
            next.skills.retain(|s| s.server_name != server);
            next.skill_servers.remove(server);
            next.derive();
            next
        });
    }

    /// Set the session server order and order the published servers by it.
    /// Servers not named keep their relative order after the named ones.
    pub fn set_server_order(&self, order: &[String]) {
        self.rcu(|current| {
            let mut next = current.clone();
            next.server_order = order.to_vec();
            let mut servers = std::mem::take(&mut next.servers);
            servers.sort_by_key(|entry| next.rank(&entry.name));
            next.servers = servers;
            next.derive();
            next
        });
    }

    /// Servers skipped while connecting this session's MCP servers.
    pub fn skipped_servers(&self) -> Vec<SkippedMcpServer> {
        self.skipped.lock().clone()
    }

    /// Record that `server` was connected with OAuth applied.
    pub fn mark_oauth_server(&self, server: &str) {
        self.oauth_servers.lock().insert(server.to_string());
    }

    /// Whether `server` was connected with OAuth applied. Only such servers
    /// can ask the user to log in: a 401 from any other server is an ordinary
    /// failure that a login with `mcp:<server>` would not fix.
    pub fn is_oauth_server(&self, server: &str) -> bool {
        self.oauth_servers.lock().contains(server)
    }

    pub fn empty() -> Arc<Self> {
        Self::new(HashMap::new(), Vec::new())
    }

    /// Load a snapshot reference for lock-free reading.
    pub fn load(&self) -> arc_swap::Guard<Arc<McpToolSnapshot>> {
        self.snapshot.load()
    }

    /// Atomically replace the snapshot.
    pub fn store(&self, snapshot: McpToolSnapshot) {
        self.snapshot.store(Arc::new(snapshot));
    }

    /// Replace one server's slice of the snapshot.
    ///
    /// `tools` / `skills` of `None` keep that server's current entries. Call
    /// this only after the network fetch finished: the closure handed to
    /// `ArcSwap::rcu` is cheap and side-effect free (it may run more than
    /// once on contention), so a concurrent tools refresh and skills refresh
    /// cannot lose each other's update. The tools hash is always reset.
    pub fn replace_server(
        &self,
        server: &str,
        tools: Option<&[Arc<querymt::mcp::adapter::McpToolAdapter>]>,
        skills: Option<&[Arc<crate::skills::mcp::McpSkill>]>,
    ) {
        self.rcu(|current| {
            let mut next = current.clone();
            match tools {
                None => next.tools_hash = None,
                Some(new_tools) => {
                    next.set_server_tools(server, new_tools.to_vec());
                    next.derive();
                }
            }
            let skills_vec = match skills {
                None => current.skills.clone(),
                Some(new_skills) => current
                    .skills
                    .iter()
                    .filter(|s| s.server_name != server)
                    .cloned()
                    .chain(new_skills.iter().cloned())
                    .collect(),
            };
            next.skills = skills_vec;
            next
        });
    }

    /// Remember that `server` can publish skills (see
    /// [`McpToolSnapshot::skill_servers`]).
    pub fn register_skill_server(
        &self,
        server: &str,
        peer: &rmcp::service::Peer<rmcp::RoleClient>,
    ) {
        self.rcu(|current| {
            let mut next = current.clone();
            next.skill_servers.insert(server.to_string(), peer.clone());
            next
        });
    }

    /// Read-modify-write the snapshot via a closure.
    ///
    /// Uses `ArcSwap::rcu` for safe concurrent updates. The closure may be
    /// called more than once on contention.
    pub fn rcu<F>(&self, f: F)
    where
        F: Fn(&McpToolSnapshot) -> McpToolSnapshot,
    {
        self.snapshot.rcu(|current| Arc::new(f(current)));
    }
}

/// The snapshot taken at the start of a turn, paired with the turn it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnSnapshot {
    pub turn_id: querymt_agent_core::model::TurnId,
    pub snapshot_id: querymt_agent_services::snapshot::SnapshotId,
}

/// Runtime state for an active session.
pub struct SessionRuntime {
    pub cwd: Option<std::path::PathBuf>,
    /// The session's MCP servers: where they came from (agent side and
    /// client side) and their live connections. Dropping the runtime ends the
    /// connections.
    pub mcp_servers: crate::agent::mcp_server_set::McpServerSet,
    /// Live MCP tool state — refreshed in-place when a server sends
    /// `tools/list_changed`.
    pub mcp_tool_state: Arc<McpToolState>,
    /// Tools the user allowed for the rest of this session (`allow_session`).
    /// Never held across `.await`.
    pub session_grants: ParkingMutex<crate::config::ToolSet>,
    /// Callable skill IDs the user allowed for the rest of this session
    /// ("Allow for this session" on a skill approval). Never held across
    /// `.await`, never shared with other sessions.
    pub skill_grants: Arc<ParkingMutex<HashSet<String>>>,
    /// Fingerprint of the skill problem list last announced to this session's
    /// clients; `None` when none was announced or the last one was empty.
    /// Never held across `.await`.
    pub announced_skill_problems: ParkingMutex<Option<querymt_agent_core::hash::RapidHash>>,
    pub tool_validator_cache: ParkingMutex<HashMap<String, Arc<jsonschema::Validator>>>,
    /// Workspace handle for duplicate code detection (built asynchronously on session start)
    pub workspace_handle: Arc<OnceCell<querymt_agent_index::WorkspaceHandle>>,
    /// Workspace tree after the last diff snapshot, keyed by root. Seeds the
    /// next pre-call scan so unchanged files (same size and mtime) are not
    /// re-hashed.
    pub last_snapshot_tree: ParkingMutex<
        Option<(
            std::path::PathBuf,
            Arc<querymt_agent_index::merkle::MerkleTree>,
        )>,
    >,
    /// Execution permit ensuring only one prompt runs at a time for this session.
    /// Uses a semaphore with capacity 1 to guarantee FIFO ordering of concurrent prompts.
    /// This prevents race conditions where user messages are inserted between
    /// tool_use and tool_result blocks, which violates LLM API requirements.
    ///
    /// When a prompt is cancelled via `cancel_session()`, the execution permit is held
    /// until the cancelled operation fully cleans up (removes from active_sessions,
    /// emits final events, etc.). This ensures the next queued prompt doesn't race
    /// with cancellation cleanup.
    pub execution_permit: Arc<tokio::sync::Semaphore>,
    /// Checkout-scoped cooperative mutation gate for worktree-aware
    /// sessions. Undo/redo (and baseline capture) hold it while writing
    /// files so a concurrent capture never observes partial restoration.
    /// Set for Git sessions when the workspace service is configured.
    pub mutation_gate: Arc<OnceCell<Arc<crate::worktree::gate::CheckoutMutationGate>>>,
    /// Session-scoped slash-command registry resolved from the session's
    /// project root (the managed checkout, else the Git root of its cwd,
    /// else the cwd itself) at materialization. Unset only when the session
    /// has no cwd or command discovery is off or unconfigured; such a
    /// session keeps the agent-level registry.
    /// Replaceable: a changed command file swaps it (see
    /// `slash_reload`); a turn loads it once, so it never sees a half-updated
    /// set.
    pub slash_registry: arc_swap::ArcSwapOption<crate::slash_commands::SlashCommandRegistry>,
    /// The project root `slash_registry` was resolved from; set together
    /// with it, and what a reload rebuilds and watches.
    pub slash_project_root: OnceCell<std::path::PathBuf>,
    /// The task watching `slash_project_root` for command file changes; it
    /// ends with this runtime.
    pub(crate) slash_watch: ParkingMutex<Option<crate::agent::slash_reload::AbortOnDrop>>,
    /// The command list the session's clients last heard of (the `commands`
    /// of `SlashCommandsChanged`, or the catalog at materialization); `Null`
    /// until recorded. A reload announces only a different list. Never held
    /// across `.await`.
    pub(crate) announced_slash_commands: ParkingMutex<serde_json::Value>,
    /// Managed checkout context is independent of cooperative locking.
    pub managed_checkout: OnceCell<bool>,
    pub(crate) workspace_activity: OnceCell<crate::worktree::gate::CheckoutActivityLease>,
    /// Rebuildable accounting projection, hydrated from the journal on first
    /// use and released with the runtime.
    accounting: OnceCell<Arc<querymt_agent_services::accounting::SessionAccounting>>,
    /// Fingerprint of the last completed main model request, for attributing
    /// cache prefix changes. Never held across `.await`.
    pub(crate) cache_prefix: ParkingMutex<crate::agent::execution::prefix::CachePrefixState>,
}

impl SessionRuntime {
    /// The user slash commands this session expands prompts with, and
    /// therefore the only ones it may advertise: the registry resolved from
    /// project root, else the agent-level `startup` registry.
    pub fn effective_slash_registry(
        &self,
        startup: &arc_swap::ArcSwap<crate::slash_commands::SlashCommandRegistry>,
    ) -> Arc<crate::slash_commands::SlashCommandRegistry> {
        self.slash_registry
            .load_full()
            .unwrap_or_else(|| startup.load_full())
    }

    /// The session's accounting projection, hydrated once per runtime.
    ///
    /// The projection is the sink's shared one for the session, so work that
    /// records outside this runtime (delegation summaries) is visible here.
    pub async fn accounting(
        &self,
        session_id: &str,
        sink: &querymt_agent_services::event_sink::EventSink,
    ) -> Result<
        Arc<querymt_agent_services::accounting::SessionAccounting>,
        querymt_agent_services::accounting::AccountingError,
    > {
        self.accounting
            .get_or_try_init(|| sink.session_accounting(session_id))
            .await
            .cloned()
    }

    /// Construct a new `SessionRuntime`, filling all bookkeeping fields with
    /// their default initial values.
    pub fn new(
        cwd: Option<std::path::PathBuf>,
        mcp_services: HashMap<
            String,
            rmcp::service::RunningService<rmcp::RoleClient, crate::elicitation::McpClientHandler>,
        >,
        mcp_tool_state: Arc<McpToolState>,
    ) -> Arc<Self> {
        Arc::new(Self {
            cwd,
            mcp_servers: crate::agent::mcp_server_set::McpServerSet::new(mcp_services),
            mcp_tool_state,
            session_grants: ParkingMutex::new(crate::config::ToolSet::new()),
            skill_grants: Arc::new(ParkingMutex::new(HashSet::new())),
            announced_skill_problems: ParkingMutex::new(None),
            tool_validator_cache: ParkingMutex::new(HashMap::new()),
            workspace_handle: Arc::new(OnceCell::new()),
            last_snapshot_tree: ParkingMutex::new(None),
            execution_permit: Arc::new(tokio::sync::Semaphore::new(1)),
            mutation_gate: Arc::new(OnceCell::new()),
            slash_registry: arc_swap::ArcSwapOption::empty(),
            slash_project_root: OnceCell::new(),
            slash_watch: ParkingMutex::new(None),
            announced_slash_commands: ParkingMutex::new(serde_json::Value::Null),
            managed_checkout: OnceCell::new(),
            workspace_activity: OnceCell::new(),
            accounting: OnceCell::new(),
            cache_prefix: ParkingMutex::new(Default::default()),
        })
    }
}

/// Policy for tool usage and availability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPolicy {
    BuiltInOnly,
    ProviderOnly,
    #[default]
    BuiltInAndProvider,
}

/// Configuration for tool access control.
#[derive(Clone, Default)]
pub struct ToolConfig {
    pub policy: ToolPolicy,
    /// When set, only tools matched by this set are available.
    pub allow: Option<crate::config::ToolSet>,
    /// Tools matched by this set are never available.
    pub deny: crate::config::ToolSet,
}

impl ToolConfig {
    /// Whether `tool` may be offered to the model and executed.
    ///
    /// One matching rule for both lists: a bare selector matches only non-MCP
    /// tools, `server.tool` that tool of that server, `server.*` every tool of
    /// the server. Deny wins over allow.
    pub fn allows(&self, tool: crate::config::ToolRef<'_>) -> bool {
        !self.deny.contains(tool) && self.allow.as_ref().is_none_or(|allow| allow.contains(tool))
    }
}

/// Policy for filesystem snapshotting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotPolicy {
    None,
    Metadata,
    Diff,
}

impl std::fmt::Display for SnapshotPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = match self {
            SnapshotPolicy::None => "none",
            SnapshotPolicy::Metadata => "metadata",
            SnapshotPolicy::Diff => "diff",
        };
        write!(f, "{}", value)
    }
}

impl std::str::FromStr for SnapshotPolicy {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "none" => Ok(Self::None),
            "metadata" => Ok(Self::Metadata),
            "diff" => Ok(Self::Diff),
            other => Err(format!(
                "Invalid snapshot_policy '{other}'. Valid options: 'none', 'metadata', 'diff'"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn test_all_builtin_tools_registered() {
        // Verify that all tools from all_builtin_tools() are registered
        let all_tools = crate::agent::builtin_tools::all_builtin_tools();

        use crate::agent::agent_config_builder::AgentConfigBuilder;
        use crate::session::sqlite_storage::SqliteStorage;
        use crate::test_utils::empty_plugin_registry;
        use std::sync::Arc;

        let (plugin_registry, _temp_dir) = empty_plugin_registry().unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let llm_config = querymt::LLMParams::new()
            .provider("test")
            .model("test-model");

        let builder = AgentConfigBuilder::new(Arc::new(plugin_registry), storage, llm_config);
        let config = builder.build();

        // Check that all tools are present
        let registered_names = config.tool_registry.names();
        for tool in &all_tools {
            assert!(
                registered_names.contains(&tool.name().to_string()),
                "Tool '{}' from all_builtin_tools() should be registered",
                tool.name()
            );
        }

        // Experimental tools may be registered outside all_builtin_tools().
        assert!(
            registered_names.len() >= all_tools.len(),
            "Registered tool count should include at least all_builtin_tools()"
        );
    }
}
