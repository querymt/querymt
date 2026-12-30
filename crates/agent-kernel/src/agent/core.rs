//! Core agent structures and basic implementations

use crate::acp::protocol::{ClientCapabilities, Implementation, ProtocolVersion};
use arc_swap::ArcSwap;
use parking_lot::Mutex as ParkingMutex;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::OnceCell;

// Kernel contract: the production code of `querymt-agent-acp`, `-mesh` and `-middleware` names this path.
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
/// Contains the tools of each server, the winning adapter per name, and a
/// change-detection hash.
/// Published atomically via [`McpToolState`]'s `ArcSwap` so readers get a
/// consistent, lock-free view while writers (rare `tools/list_changed`
/// notifications) simply swap in a new snapshot.
#[derive(Clone, Default)]
pub struct McpToolSnapshot {
    /// The winning adapter of every offered tool name, derived from
    /// [`servers`](Self::servers): the first server in session order that
    /// provides a name wins.
    pub tools: HashMap<String, Arc<querymt::mcp::adapter::McpToolAdapter>>,
    /// The tools each connected server provides, in session server order,
    /// including names another server hides.
    pub servers: Vec<ServerTools>,
    /// The session's server order (effective server list, then anything else
    /// such as preconnected peers). Fixes `servers` order and so which server
    /// wins a duplicate tool name, whatever order the servers connected in.
    pub server_order: Vec<String>,
    /// Skills published by this session's eligible MCP servers (MCP Skills
    /// extension). Updated together with the tools so one snapshot is always
    /// consistent.
    pub skills: Vec<Arc<crate::agent::mcp_skills::McpSkill>>,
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

pub(crate) enum OrderedMcpServer {
    Peer(ServerTools),
    Native(String, Vec<Arc<crate::agent::native_mcp::NativeTool>>),
}

impl OrderedMcpServer {
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Peer(peer) => &peer.name,
            Self::Native(name, _) => name,
        }
    }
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

    /// Derive `tools` from `servers`: the first server in order that
    /// provides a name wins.
    fn derive(&mut self) {
        use querymt::tool_decorator::CallFunctionTool;
        let mut tools = HashMap::new();
        for entry in &self.servers {
            for adapter in &entry.tools {
                tools
                    .entry(adapter.descriptor().function.name)
                    .or_insert_with(|| Arc::clone(adapter));
            }
        }
        self.tools = tools;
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

/// Which connection of each server may write to a [`McpToolState`].
///
/// Every connection attempt takes a generation from `begin_connect`; the
/// generation of the connection that was published is the `live` one of its
/// server. Notification handlers carry the generation of their connection
/// and write only while it is the live (or the pending) one, so a late
/// `tools/list_changed` of a replaced or removed connection is dropped, and of
/// two overlapping attempts for one name only the latest can be published.
#[derive(Default)]
struct Connections {
    next_generation: u64,
    /// Attempts that are not published yet, one per server (the latest).
    pending: HashMap<String, PendingEntry>,
    /// The generation published for each server.
    live: HashMap<String, u64>,
    native_catalogs: HashMap<String, crate::agent::native_mcp::NativeCatalog>,
    independent_order: Vec<String>,
    native_cache_epoch: u64,
    native_closed: bool,
}

struct PendingEntry {
    generation: u64,
    stale: Arc<std::sync::atomic::AtomicBool>,
}

type ConnectionRegistry = Arc<ParkingMutex<Connections>>;

/// A connection that has not been published to a [`McpToolState`] yet.
///
/// While it lives, a `tools/list_changed` notification of its server marks it
/// stale instead of touching the tool state. Dropping it (connection failed
/// or abandoned) forgets the attempt. Starting another attempt for the same
/// server supersedes it: it can no longer be published.
pub struct PendingConnection {
    server: String,
    generation: u64,
    stale: Arc<std::sync::atomic::AtomicBool>,
    /// Publish as listed even when the server announced a change.
    accept_stale: std::sync::atomic::AtomicBool,
    registry: ConnectionRegistry,
}

impl PendingConnection {
    /// The generation of this attempt; give it to the connection's handler.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether the server announced a changed tool list before publication.
    pub fn is_stale(&self) -> bool {
        self.stale.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Clear the stale flag before listing the tools again.
    pub fn clear_stale(&self) {
        self.stale.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Stop waiting for a quiet server: publish what was listed last.
    pub fn accept_stale(&self) {
        self.accept_stale
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn blocks_publication(&self) -> bool {
        self.is_stale() && !self.accept_stale.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for PendingConnection {
    fn drop(&mut self) {
        let mut registry = self.registry.lock();
        if registry
            .pending
            .get(&self.server)
            .is_some_and(|entry| entry.generation == self.generation)
        {
            registry.pending.remove(&self.server);
        }
    }
}

/// What a connection's handler must do with a list-changed notification
/// (see [`McpToolState::classify_list_change`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListChange {
    /// The connection is not published yet and was marked stale; it is
    /// listed again when it is published. Do nothing.
    Pending,
    /// The connection is the server's published one: refresh it.
    Current,
    /// The connection was replaced or removed. Do nothing.
    Obsolete,
}

/// The result of [`McpToolState::publish_server`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishOutcome {
    Published,
    /// The server announced a change since it was listed; list it again.
    Stale,
    /// Another attempt for the server started (or the attempt ended): nothing
    /// was published.
    Superseded,
}

/// Everything one connected server contributes to the session, applied at
/// once by [`McpToolState::publish_server`].
pub struct ServerPublication {
    pub server: String,
    pub tools: Vec<Arc<querymt::mcp::adapter::McpToolAdapter>>,
    /// `None` keeps the server's current skills (discovery failed or the
    /// server is not eligible).
    pub skills: Option<Vec<Arc<crate::agent::mcp_skills::McpSkill>>>,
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
    /// Pending and published connection generations (see [`Connections`]).
    /// Also serializes every write that a connection's handler may make.
    connections: ConnectionRegistry,
}

/// A change of the session's MCP servers, applied by
/// [`McpToolState::commit_servers`] as one update.
#[derive(Default)]
pub struct ServerCommit<'a> {
    /// The new session server order; `None` keeps the current one.
    pub order: Option<Vec<String>>,
    /// Servers that leave the session (tools, skills, skill peer, OAuth mark,
    /// skipped entry).
    pub remove: Vec<String>,
    /// Servers that are published, with their connection attempt. An attempt
    /// that is not the latest of its server is not published.
    pub publish: Vec<(ServerPublication, Option<&'a PendingConnection>)>,
    /// Servers left out of the session; each replaces its earlier entry.
    pub skipped: Vec<SkippedMcpServer>,
}

/// What [`McpToolState::commit_servers`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CommitOutcome {
    /// Servers whose attempt was superseded and therefore not published.
    pub superseded: Vec<String>,
}

pub(crate) enum ScopedServerCommitError {
    Stale(Vec<String>),
    Revoked,
}

pub use crate::control::notifications::SkippedMcpServer;

impl McpToolState {
    /// A state with `adapters`, grouped per server in the order given (the
    /// session order is the order each server first appears).
    pub fn new(adapters: Vec<Arc<querymt::mcp::adapter::McpToolAdapter>>) -> Arc<Self> {
        let mut servers: Vec<ServerTools> = Vec::new();
        for adapter in adapters {
            let server = adapter.server_name().to_string();
            match servers.iter_mut().find(|entry| entry.name == server) {
                Some(entry) => entry.tools.push(adapter),
                None => servers.push(ServerTools {
                    name: server,
                    tools: vec![adapter],
                }),
            }
        }
        let server_order = servers.iter().map(|entry| entry.name.clone()).collect();
        let mut snapshot = McpToolSnapshot {
            servers,
            server_order,
            ..McpToolSnapshot::default()
        };
        snapshot.derive();
        Arc::new(Self {
            snapshot: ArcSwap::from_pointee(snapshot),
            skipped: ParkingMutex::new(Vec::new()),
            oauth_servers: ParkingMutex::new(HashSet::new()),
            connections: Arc::new(ParkingMutex::new(Connections::default())),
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

    /// Start tracking a connection attempt of `server` that is not published
    /// yet. The attempt takes a new generation (give it to the connection's
    /// handler) and supersedes an earlier unpublished attempt of the same
    /// server. A `tools/list_changed` of the server then marks it stale (see
    /// [`Self::classify_list_change`]) instead of publishing it.
    pub fn begin_connect(&self, server: &str) -> PendingConnection {
        let stale = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut connections = self.connections.lock();
        connections.next_generation += 1;
        let generation = connections.next_generation;
        connections.pending.insert(
            server.to_string(),
            PendingEntry {
                generation,
                stale: Arc::clone(&stale),
            },
        );
        drop(connections);
        PendingConnection {
            server: server.to_string(),
            generation,
            stale,
            accept_stale: std::sync::atomic::AtomicBool::new(false),
            registry: Arc::clone(&self.connections),
        }
    }

    /// What the handler of a connection with `generation` does with a
    /// list-changed notification of `server`. A connection that is not
    /// published yet is marked stale. `None` is a connection without a
    /// generation (preconnected peers, test harnesses): never obsolete.
    pub fn classify_list_change(&self, server: &str, generation: Option<u64>) -> ListChange {
        let connections = self.connections.lock();
        match (connections.pending.get(server), generation) {
            (Some(entry), Some(g)) if entry.generation == g => {
                entry.stale.store(true, std::sync::atomic::Ordering::SeqCst);
                ListChange::Pending
            }
            (Some(entry), None) => {
                entry.stale.store(true, std::sync::atomic::Ordering::SeqCst);
                ListChange::Pending
            }
            (_, Some(g)) => {
                if connections.live.get(server) == Some(&g) {
                    ListChange::Current
                } else {
                    ListChange::Obsolete
                }
            }
            (None, None) => ListChange::Current,
        }
    }

    /// Publish a connected server: its tools in session order, its skills and
    /// skill peer, its OAuth mark, and no skipped entry any more. One
    /// snapshot swap, so readers see the server whole or not at all.
    ///
    /// With a `pending` connection, a stale one is not published
    /// ([`PublishOutcome::Stale`]): list the tools again (after
    /// `clear_stale`) and retry. A superseded one is not published either.
    /// The checks and the publication are one step against the notification
    /// handler, so no announced change is lost.
    pub fn publish_server(
        &self,
        publication: ServerPublication,
        pending: Option<&PendingConnection>,
    ) -> PublishOutcome {
        match self.commit_servers(ServerCommit {
            publish: vec![(publication, pending)],
            ..ServerCommit::default()
        }) {
            Err(_) => PublishOutcome::Stale,
            Ok(outcome) if !outcome.superseded.is_empty() => PublishOutcome::Superseded,
            Ok(_) => PublishOutcome::Published,
        }
    }

    /// Apply a change of the session's servers as one update: readers see the
    /// old server set or the new one, never a mix. Nothing changes and the
    /// names of the stale servers are returned when a publication is stale
    /// (the caller lists them again and retries). Removal happens before
    /// publication, and `skipped` is recorded last.
    ///
    /// This is the one place a server leaves or enters the tool state on
    /// purpose; a connection that was replaced or removed loses the right to
    /// write (see [`Connections`]).
    pub fn commit_servers(&self, commit: ServerCommit<'_>) -> Result<CommitOutcome, Vec<String>> {
        match self.commit_servers_scoped(commit, &mut Vec::new(), None) {
            Ok(outcome) => Ok(outcome),
            Err(ScopedServerCommitError::Stale(names)) => Err(names),
            Err(ScopedServerCommitError::Revoked) => unreachable!("peer-only commit"),
        }
    }

    pub(crate) fn commit_servers_scoped(
        &self,
        commit: ServerCommit<'_>,
        native: &mut Vec<crate::agent::native_mcp::NativeCatalog>,
        scope: Option<&crate::agent::native_mcp::NativeMcpScope>,
    ) -> Result<CommitOutcome, ScopedServerCommitError> {
        let ServerCommit {
            order,
            remove,
            publish,
            skipped,
        } = commit;
        let mut connections = self.connections.lock();

        let mut stale = Vec::new();
        let mut superseded = Vec::new();
        let mut accepted = Vec::new();
        for (publication, pending) in publish {
            let Some(pending) = pending else {
                accepted.push((publication, None));
                continue;
            };
            let current = connections
                .pending
                .get(&pending.server)
                .is_some_and(|entry| entry.generation == pending.generation);
            if !current {
                superseded.push(publication.server.clone());
            } else if pending.blocks_publication() {
                stale.push(publication.server.clone());
            } else {
                accepted.push((publication, Some(pending.generation)));
            }
        }
        if scope.is_some_and(|scope| connections.native_closed || !scope.is_live())
            || native
                .iter()
                .any(|catalog| catalog.route.lifetime.is_cancelled())
        {
            return Err(ScopedServerCommitError::Revoked);
        }
        if !stale.is_empty() {
            return Err(ScopedServerCommitError::Stale(stale));
        }

        // Servers whose published connection is replaced by another one.
        let mut replaced = Vec::new();
        for server in &remove {
            connections.live.remove(server);
            connections.pending.remove(server);
            connections.native_catalogs.remove(server);
        }
        for (publication, generation) in &accepted {
            connections.native_catalogs.remove(&publication.server);
            connections.pending.remove(&publication.server);
            let previous = match generation {
                Some(generation) => connections
                    .live
                    .insert(publication.server.clone(), *generation),
                None => connections.live.remove(&publication.server),
            };
            if previous.is_some() && previous != *generation {
                replaced.push(publication.server.clone());
            }
        }
        {
            let mut oauth = self.oauth_servers.lock();
            for server in &remove {
                oauth.remove(server);
            }
            for (publication, _) in &accepted {
                if publication.oauth {
                    oauth.insert(publication.server.clone());
                } else {
                    oauth.remove(&publication.server);
                }
            }
        }
        {
            let mut list = self.skipped.lock();
            list.retain(|entry| {
                !remove.contains(&entry.server_name)
                    && !accepted.iter().any(|(p, _)| p.server == entry.server_name)
            });
        }
        for entry in skipped {
            self.set_skipped_server(entry);
        }

        self.rcu(|current| {
            let mut next = current.clone();
            if let Some(order) = &order {
                next.server_order.clone_from(order);
            }
            for server in remove.iter().chain(replaced.iter()) {
                next.servers.retain(|entry| &entry.name != server);
                next.skills.retain(|s| &s.server_name != server);
                next.skill_servers.remove(server);
            }
            for (publication, _) in &accepted {
                next.set_server_tools(&publication.server, publication.tools.clone());
                if let Some(skills) = &publication.skills {
                    next.skills.retain(|s| s.server_name != publication.server);
                    next.skills.extend(skills.iter().cloned());
                }
                if let Some(peer) = &publication.skill_peer {
                    next.skill_servers
                        .insert(publication.server.clone(), peer.clone());
                }
            }
            if order.is_some() {
                let mut servers = std::mem::take(&mut next.servers);
                servers.sort_by_key(|entry| next.rank(&entry.name));
                next.servers = servers;
            }
            next.derive();
            next
        });
        for catalog in native.drain(..) {
            connections
                .native_catalogs
                .insert(catalog.route.name.clone(), catalog);
        }
        Ok(CommitOutcome { superseded })
    }

    /// Drop everything of `server`: its tools, skills, skill peer, OAuth
    /// mark and skipped entry, and the right of its connection to write. A
    /// name it hid goes back to the next server that provides it.
    pub fn remove_server(&self, server: &str) {
        let _ = self.commit_servers(ServerCommit {
            remove: vec![server.to_string()],
            ..ServerCommit::default()
        });
    }

    pub(crate) fn publish_native_catalog(
        &self,
        name: String,
        catalog: crate::agent::native_mcp::NativeCatalog,
    ) {
        self.connections
            .lock()
            .native_catalogs
            .insert(name, catalog);
    }

    #[cfg(test)]
    pub(crate) fn native_catalog_tools(&self, name: &str) -> Option<Vec<querymt::chat::Tool>> {
        let connections = self.connections.lock();
        let catalog = connections.native_catalogs.get(name)?;
        catalog.route.is_active().then(|| {
            catalog
                .tools
                .iter()
                .map(|tool| tool.descriptor.clone())
                .collect()
        })
    }

    pub(crate) fn has_native_route(
        &self,
        name: &str,
        scope: &crate::agent::native_mcp::NativeMcpScope,
    ) -> bool {
        self.connections
            .lock()
            .native_catalogs
            .get(name)
            .is_some_and(|catalog| {
                catalog.route.is_active() && catalog.route.scope.same_connection(scope)
            })
    }

    pub(crate) fn active_independent_names(&self) -> Vec<String> {
        let connections = self.connections.lock();
        connections
            .independent_order
            .iter()
            .filter(|name| {
                connections
                    .native_catalogs
                    .get(*name)
                    .is_some_and(|c| c.route.is_active())
            })
            .cloned()
            .collect()
    }

    pub(crate) fn independent_name_conflict(&self, name: &str) -> bool {
        self.connections
            .lock()
            .independent_order
            .iter()
            .any(|entry| entry == name)
    }

    pub(crate) fn publish_independent_catalog(
        &self,
        catalog: crate::agent::native_mcp::NativeCatalog,
    ) -> bool {
        let mut connections = self.connections.lock();
        let name = &catalog.route.name;
        if connections.native_closed
            || catalog.route.lifetime.is_cancelled()
            || !catalog.route.scope.is_live()
            || connections.native_catalogs.contains_key(name)
            || self.load().server_tools(name).is_some()
        {
            return false;
        }
        connections.independent_order.push(name.clone());
        connections.native_catalogs.insert(name.clone(), catalog);
        true
    }

    pub(crate) fn watch_native_route(
        self: &Arc<Self>,
        route: Arc<crate::agent::native_mcp::NativeRoute>,
        sink: &Arc<querymt_agent_services::event_sink::EventSink>,
        session: &str,
    ) {
        let tools = Arc::downgrade(self);
        let sink = Arc::downgrade(sink);
        let session = session.to_owned();
        tokio::spawn(async move {
            route.lifetime.cancelled().await;
            // Replacement and teardown also cancel the old route. Only a
            // still-published generation needs removal and a change hint.
            if let Some(tools) = tools.upgrade()
                && tools.remove_native_catalog(|current| Arc::ptr_eq(current, &route))
                && let Some(sink) = sink.upgrade()
            {
                sink.session_stream(&session)
                    .emit(querymt_agent_core::events::AgentEventKind::ToolsChanged);
            }
        });
    }

    pub(crate) fn remove_native_catalog(
        &self,
        matches: impl Fn(&Arc<crate::agent::native_mcp::NativeRoute>) -> bool,
    ) -> bool {
        let mut connections = self.connections.lock();
        let catalogs = &mut connections.native_catalogs;
        let Some(catalog) = catalogs.values().find(|catalog| matches(&catalog.route)) else {
            return false;
        };
        let name = catalog.route.name.clone();
        catalogs.remove(&name);
        connections.independent_order.retain(|entry| entry != &name);
        true
    }

    pub(crate) fn retire_native_catalogs(&self) {
        let mut connections = self.connections.lock();
        connections.native_closed = true;
        connections.native_catalogs.clear();
        connections.independent_order.clear();
    }

    pub(crate) fn invalidate_native_cache(&self) {
        let mut connections = self.connections.lock();
        connections.native_cache_epoch = connections.native_cache_epoch.wrapping_add(1);
        for catalog in connections.native_catalogs.values_mut() {
            catalog.page_hints.clear();
            catalog.tools.clear();
        }
    }

    pub(crate) async fn refresh_native_catalogs(&self) -> bool {
        let routes: Vec<_> = self
            .connections
            .lock()
            .native_catalogs
            .values()
            .filter(|catalog| !catalog.is_fresh() && catalog.route.is_active())
            .map(|catalog| catalog.route.clone())
            .collect();
        let mut changed = false;
        for route in routes {
            // Do not let an overlapping inventory or model read reuse expired pages.
            let _refresh = tokio::select! {
                biased;
                _ = route.lifetime.cancelled() => continue,
                guard = route.refresh.lock() => guard,
            };
            let epoch = {
                let connections = self.connections.lock();
                if connections
                    .native_catalogs
                    .get(&route.name)
                    .is_none_or(|catalog| {
                        !Arc::ptr_eq(&route, &catalog.route) || catalog.is_fresh()
                    })
                {
                    continue;
                }
                connections.native_cache_epoch
            };
            let result = crate::agent::native_mcp::read_catalog(&route).await;
            let mut connections = self.connections.lock();
            let valid = connections.native_cache_epoch == epoch;
            let Some(catalog) = connections.native_catalogs.get_mut(&route.name) else {
                continue;
            };
            if !Arc::ptr_eq(&route, &catalog.route) || route.lifetime.is_cancelled() {
                continue;
            }
            let (mut tools, hints) = if valid {
                result.unwrap_or_default()
            } else {
                // Neither the old snapshot nor the in-flight response belongs to the new policy.
                Default::default()
            };
            catalog.page_hints = hints;
            use crate::agent::native_mcp::NativeTool;
            let same_definition = |a: &NativeTool, b: &NativeTool| {
                a.descriptor == b.descriptor
                    && a.output_definition == b.output_definition
                    && a.requires_approval == b.requires_approval
            };
            let mut pairs = catalog.tools.iter().zip(&tools);
            if catalog.tools.len() != tools.len() || !pairs.all(|(a, b)| same_definition(a, b)) {
                for tool in &mut tools {
                    if let Some(previous) =
                        catalog.tools.iter().find(|old| same_definition(old, tool))
                    {
                        *tool = previous.clone();
                    }
                }
                catalog.tools = tools;
                changed = true;
            }
        }
        changed
    }

    pub(crate) fn ordered_servers(&self) -> Vec<OrderedMcpServer> {
        let connections = self.connections.lock();
        let peers = self.load();
        let mut servers: Vec<_> = peers
            .servers
            .iter()
            .cloned()
            .map(OrderedMcpServer::Peer)
            .collect();
        servers.extend(
            connections
                .native_catalogs
                .iter()
                .filter(|(_, catalog)| {
                    catalog.route.attachment.is_none() && catalog.route.is_active()
                })
                .map(|(name, catalog)| {
                    OrderedMcpServer::Native(name.clone(), catalog.tools.clone())
                }),
        );
        servers.sort_by_key(|server| peers.rank(server.name()));
        servers.extend(connections.independent_order.iter().filter_map(|name| {
            let catalog = connections.native_catalogs.get(name)?;
            catalog
                .route
                .is_active()
                .then(|| OrderedMcpServer::Native(name.clone(), catalog.tools.clone()))
        }));
        servers
    }

    pub(crate) fn native_tool_is_current(
        &self,
        tool: &Arc<crate::agent::native_mcp::NativeTool>,
    ) -> bool {
        tool.route.is_active()
            && self
                .connections
                .lock()
                .native_catalogs
                .get(&tool.route.name)
                .is_some_and(|catalog| catalog.tools.iter().any(|entry| Arc::ptr_eq(tool, entry)))
    }

    /// Set the session server order and order the published servers by it.
    /// Servers not named keep their relative order after the named ones.
    pub fn set_server_order(&self, order: &[String]) {
        let _ = self.commit_servers(ServerCommit {
            order: Some(order.to_vec()),
            ..ServerCommit::default()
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
        Self::new(Vec::new())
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
    /// cannot lose each other's update.
    pub fn replace_server(
        &self,
        server: &str,
        tools: Option<&[Arc<querymt::mcp::adapter::McpToolAdapter>]>,
        skills: Option<&[Arc<crate::agent::mcp_skills::McpSkill>]>,
    ) {
        self.rcu(|current| {
            let mut next = current.clone();
            if let Some(new_tools) = tools {
                next.set_server_tools(server, new_tools.to_vec());
                next.derive();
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

    /// [`Self::replace_server`] for a connection's handler: applied only
    /// while the connection with `generation` is the server's published one
    /// (a replaced or removed connection must not write its server back).
    /// Returns whether it was applied. `None` is never refused.
    pub fn replace_server_if_current(
        &self,
        server: &str,
        generation: Option<u64>,
        tools: Option<&[Arc<querymt::mcp::adapter::McpToolAdapter>]>,
        skills: Option<&[Arc<crate::agent::mcp_skills::McpSkill>]>,
    ) -> bool {
        let connections = self.connections.lock();
        if generation.is_some_and(|g| connections.live.get(server) != Some(&g)) {
            return false;
        }
        self.replace_server(server, tools, skills);
        true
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

    /// [`Self::register_skill_server`] for a connection's handler, guarded
    /// like [`Self::replace_server_if_current`].
    pub fn register_skill_server_if_current(
        &self,
        server: &str,
        generation: Option<u64>,
        peer: &rmcp::service::Peer<rmcp::RoleClient>,
    ) -> bool {
        let connections = self.connections.lock();
        if generation.is_some_and(|g| connections.live.get(server) != Some(&g)) {
            return false;
        }
        self.register_skill_server(server, peer);
        true
    }

    /// The skill peer of `server` with the generation of the connection it
    /// belongs to (for refresh-on-miss, which then writes with
    /// [`Self::replace_server_if_current`]).
    pub fn skill_server(
        &self,
        server: &str,
    ) -> Option<(rmcp::service::Peer<rmcp::RoleClient>, Option<u64>)> {
        let connections = self.connections.lock();
        let peer = self.snapshot.load().skill_servers.get(server).cloned()?;
        Some((peer, connections.live.get(server).copied()))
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
    // Weak identities do not keep retired definitions or routes alive.
    pub(crate) native_grants:
        ParkingMutex<Vec<std::sync::Weak<crate::agent::native_mcp::NativeTool>>>,
    /// What extensions keep for this session (design D7): skill grants, the
    /// announced skill problems, the slash registry and its watch. Dropped
    /// with the runtime.
    pub(crate) ext: crate::extension::SessionExt,
    /// Hash of the tools the session's previous turn offered; `None` before
    /// its first turn. A turn that offers another set sends
    /// `AgentEventKind::ToolsAvailable` (the first turn too) and, after the
    /// first turn, `AgentEventKind::ToolsChanged`. Never held across `.await`.
    pub(crate) last_offered_tools: ParkingMutex<Option<querymt_agent_core::hash::RapidHash>>,
    /// What each tool name of the session's last model request was offered
    /// as; `None` before its first request. Set when a request is built and
    /// read when its calls are prepared (one run at a time, see
    /// `execution_permit`). Never held across `.await`.
    pub(crate) offered_bindings:
        ParkingMutex<Option<Arc<crate::agent::agent_config::OfferedBindings>>>,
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
    /// Managed checkout context is independent of cooperative locking.
    pub managed_checkout: OnceCell<bool>,
    pub(crate) workspace_activity: OnceCell<Arc<crate::worktree::gate::CheckoutActivityLease>>,
    /// Rebuildable accounting projection, hydrated from the journal on first
    /// use and released with the runtime.
    accounting: OnceCell<Arc<querymt_agent_services::accounting::SessionAccounting>>,
    /// Fingerprint of the last completed main model request, for attributing
    /// cache prefix changes. Never held across `.await`.
    pub(crate) cache_prefix: ParkingMutex<crate::agent::execution::prefix::CachePrefixState>,
    /// How far the provider's prompt token counts run above our estimates in
    /// this session, learned from every counted request and kept across runs.
    /// Never held across `.await`.
    pub(crate) token_calibration: ParkingMutex<crate::session::context_budget::Calibration>,
}

impl SessionRuntime {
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
            native_grants: ParkingMutex::default(),
            ext: Default::default(),
            last_offered_tools: ParkingMutex::new(None),
            offered_bindings: ParkingMutex::new(None),
            tool_validator_cache: ParkingMutex::new(HashMap::new()),
            workspace_handle: Arc::new(OnceCell::new()),
            last_snapshot_tree: ParkingMutex::new(None),
            execution_permit: Arc::new(tokio::sync::Semaphore::new(1)),
            mutation_gate: Arc::new(OnceCell::new()),
            managed_checkout: OnceCell::new(),
            workspace_activity: OnceCell::new(),
            accounting: OnceCell::new(),
            cache_prefix: ParkingMutex::new(Default::default()),
            token_calibration: ParkingMutex::new(Default::default()),
        })
    }
}

// Kernel contract: the production code of `querymt-agent-mesh` and `querymt-agent-skills` names this path.
pub use crate::config::ToolPolicy;

/// Configuration for tool access control.
#[derive(Clone, Default)]
pub struct ToolConfig {
    pub policy: ToolPolicy,
    /// When set, only tools matched by this set are available.
    pub allow: Option<crate::config::ToolSet>,
    /// Tools matched by this set are never available.
    pub deny: crate::config::ToolSet,
    /// Client-supplied MCP servers whose tools the allow list and the policy
    /// do not hide (design D14). Never configured: it is derived from the
    /// session's server list for each turn by [`ToolConfig::with_attached`].
    pub attached: std::collections::HashSet<String>,
    /// Keep client-supplied servers under the allow list and the policy like
    /// agent-provided ones (`strict_tools`).
    pub strict_mcp: bool,
}

impl ToolConfig {
    /// Whether `tool` may be offered to the model and executed.
    ///
    /// One matching rule for both lists: a bare selector matches only non-MCP
    /// tools, `server.tool` that tool of that server, `server.*` every tool of
    /// the server. Deny wins over allow. A tool of an `attached` server is
    /// admitted past the allow list (never past the deny list).
    pub fn allows(&self, tool: crate::config::ToolRef<'_>) -> bool {
        !self.deny.contains(tool)
            && (self.allow.as_ref().is_none_or(|allow| allow.contains(tool))
                || self.admits_attached(tool.server))
    }

    /// Whether `server` is an attached server this configuration admits.
    pub(crate) fn admits_attached(&self, server: Option<&str>) -> bool {
        server.is_some_and(|server| self.attached.contains(server))
    }

    /// Whether the policy includes built-in tools. A tool of a source the
    /// policy excludes claims no name: neither offered nor run.
    pub(crate) fn includes_builtin(&self) -> bool {
        matches!(
            self.policy,
            ToolPolicy::BuiltInOnly | ToolPolicy::BuiltInAndProvider
        )
    }

    /// Whether the policy includes provider tools.
    pub(crate) fn includes_provider(&self) -> bool {
        matches!(
            self.policy,
            ToolPolicy::ProviderOnly | ToolPolicy::BuiltInAndProvider
        )
    }

    /// Whether the policy includes the tools of MCP server `server`: under
    /// any policy that includes provider tools, and an attached server under
    /// every policy (D14).
    pub(crate) fn includes_mcp_server(&self, server: &str) -> bool {
        self.includes_provider() || self.admits_attached(Some(server))
    }

    /// This configuration for a session whose servers are `servers`: the
    /// client-supplied servers that no agent-provided server shares a name
    /// with are admitted, unless `strict_mcp` is set. A same-named server
    /// overrides an agent-provided one and keeps the agent's rules.
    pub(crate) fn with_attached(
        &self,
        servers: &crate::agent::mcp_server_set::McpServerSet,
        independent: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut config = self.clone();
        config.attached = if self.strict_mcp {
            Default::default()
        } else {
            let base: std::collections::HashSet<String> = servers
                .base()
                .iter()
                .map(|server| crate::agent::mcp::get_mcp_server_name(server).to_string())
                .collect();
            servers
                .client_names()
                .into_iter()
                .chain(independent)
                .filter(|name| !base.contains(name))
                .collect()
        };
        config
    }
}

pub(crate) use querymt_agent_core::config::execution::SnapshotPolicy;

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
