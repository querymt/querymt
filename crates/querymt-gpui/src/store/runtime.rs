use super::*;
use crate::util::known_name;

#[derive(Clone, Debug, PartialEq, Default)]
pub enum ConnState {
    #[default]
    Idle,
    Connecting,
    Connected,
    Failed(String),
}

/// An OAuth flow waiting for the user to paste the callback code.
#[derive(Clone, Debug)]
pub struct OAuthFlow {
    pub provider: String,
    pub flow_id: String,
    pub needs_code: bool,
}

/// The agent's connection: its state, the client, the tasks that run on it, and what it reported about itself.
#[derive(Default)]
pub struct Connection {
    pub state: ConnState,
    pub agent_title: Option<String>,
    pub agent_version: Option<String>,
    pub capabilities: Option<Value>,
    /// Whether the agent's `session_title` service can regenerate titles.
    pub regenerates_titles: bool,
    pub log: agent_log::AgentLog,
    /// JSON-RPC traffic across reconnects (debug events, Developer mode).
    pub wire: Rc<crate::rpc_log::WireLog>,
    pub pid: Option<u32>,
    /// Whether the local agent process was started allowed to report to
    /// QueryMT; a change of the choice reaches it on its next start.
    pub(super) started_telemetry: bool,
    /// Set when the local agent process has exited; what an install waits on.
    pub(super) exit: Option<transport::Exit>,
    pub(super) connected_at: Option<f64>,
    pub busy: bool,
    pub(super) rpc: Option<Rc<RpcClient>>,
    pub(super) tasks: Vec<Task<()>>,
    pub(super) generation: u64,
    /// Consecutive automatic reconnect attempts since the last success.
    pub(super) reconnect_attempt: u32,
}

/// The agent's session catalog and what the app knows about it.
#[derive(Default)]
pub struct Catalog {
    pub sessions: Vec<SessionSummary>,
    pub sessions_loaded: bool,
    /// Older catalog pages are still loading after the first one was shown.
    pub catalog_loading: bool,
    /// Why the last `session/list` failed; cleared by the next success.
    pub sessions_error: Option<String>,
    /// Session ids with a pin / lifecycle / delete request in flight.
    pub session_pending: std::collections::HashSet<String>,
    /// Session id -> error of its last failed action.
    pub session_errors: HashMap<String, String>,
    /// `initialize` advertised `sessionCapabilities.delete`.
    pub can_delete_sessions: bool,
    /// `initialize` advertised `sessionCapabilities.fork`.
    pub can_fork_sessions: bool,
    /// Parent session id -> its loaded direct children.
    pub children: HashMap<String, ChildList>,
    pub(super) title_order: titles::TitleOrder,
    pub(super) refresh_scheduled: bool,
    /// The connection generation a pinned-list refresh after `pinsChanged`
    /// is pending for. A newer generation dropped that task, so a pending
    /// mark of an older one blocks nothing.
    pub(super) pins_refresh_scheduled: Option<u64>,
}

/// The agent's models: the list, its read counters and the recipes.
#[derive(Default)]
pub struct ModelsState {
    pub models: Vec<Model>,
    /// `_querymt/models` answered (or failed) since connecting.
    pub models_loaded: bool,
    /// Provider -> why the agent could not list its models
    /// (`meta.provider_errors` of `_querymt/models`).
    pub model_errors: std::collections::BTreeMap<String, String>,
    /// A `querymt/models/changed` arrived while models were being read.
    pub(super) models_reload_queued: bool,
    /// The last models read started, and the one whose answer is shown:
    /// a read never replaces the answer of a later one.
    pub(super) models_read_started: u64,
    pub(super) models_read_applied: u64,
    /// Recipe downloads, the pick that waits for one, and notices (`store::recipes`).
    pub(super) recipes: recipes::RecipeState,
}

/// The agent's mesh: status, peers, sharing and invites.
#[derive(Default)]
pub struct MeshState {
    pub mesh: Option<MeshStatus>,
    pub mesh_nodes: Vec<MeshNode>,
    pub mesh_invites: Vec<MeshInvite>,
    /// Peers with a saved sharing policy, online or not (`managed_peer_ids`).
    pub managed_peers: Vec<String>,
    /// Peer id -> what this machine and the peer share with each other.
    pub sharing: mesh_access::SharingMap,
    pub(super) remote_usage_wake: Option<(f64, Task<()>)>,
    /// Peer id -> its last known node label, so a peer that went offline
    /// keeps its name while the app runs.
    pub peer_labels: HashMap<String, String>,
    /// URL of the invite created most recently in this app session.
    pub last_invite: Option<String>,
    /// Why the last `createInvite` failed (shown in the Invite dialog,
    /// not on the page); cleared by the next attempt.
    pub invite_error: Option<String>,
    /// Invite id -> its link, for invites created in this app session (the
    /// agent's list does not return links), so a pending row can show it again.
    pub invite_links: HashMap<String, String>,
    /// The Invite dialog's current `createInvite`: an answer to an earlier
    /// one (the dialog was closed meanwhile) shows nothing.
    pub(super) invite_request: u64,
    /// The connection generation a mesh re-read after `mesh/joined`,
    /// `mesh/left` or `peerExpired` is pending for (see above).
    pub(super) mesh_refresh_scheduled: Option<u64>,
}

/// Providers, accounts and sign-in of the agent.
#[derive(Default)]
pub struct AuthState {
    /// Model providers of `_querymt/auth/status`.
    pub providers: Vec<ProviderAuth>,
    /// MCP server logins (`mcp:<server>`) of `_querymt/auth/status`: they
    /// share the auth methods but are not model providers.
    pub mcp_servers: Vec<ProviderAuth>,
    /// `_querymt/auth/status` answered since connecting.
    pub providers_loaded: bool,
    /// Why the last `_querymt/auth/status` failed.
    pub(super) providers_error: Option<String>,
    /// Plan, usage limits and credits per provider (`querymt/auth/account`).
    pub accounts: accounts::Accounts,
    pub(super) profiles: Vec<Profile>,
    /// The profile the agent starts sessions on when none is asked for
    /// (`active_profile_id` of `_querymt/profiles`).
    pub(super) active_profile: Option<String>,
    pub oauth: Option<OAuthFlow>,
}

#[derive(Default)]
pub struct AgentRuntime {
    /// The agent's connection: its state, the client, the tasks that run on it, and what it reported about itself.
    pub connection: Connection,
    /// Managed git worktrees, when `initialize` advertises them.
    pub worktrees: Option<launch::WorktreeSupport>,
    /// Profiles of mesh peers, loaded when one is chosen as launch target.
    pub(super) peer_profiles: launch::PeerProfileMap,
    /// Delegate routing per session id.
    pub(super) delegates: HashMap<String, delegates::DelegateState>,
    /// The agent's models: the list, its read counters and the recipes.
    pub models_state: ModelsState,
    /// The agent's session catalog and what the app knows about it.
    pub catalog: Catalog,
    pub(super) delegate_references: DelegateReferences,
    pub(crate) schedules: automations::ScheduleCatalog,
    /// The agent's mesh: status, peers, sharing and invites.
    pub mesh_state: MeshState,
    /// Providers, accounts and sign-in of the agent.
    pub auth_state: AuthState,
    /// Error from the last settings/mesh action, shown inline.
    pub action_error: Option<String>,
    /// Last maintenance outcome: (message, is_error).
    pub maintenance: Option<(String, bool)>,
    /// (plugin, message) of failed plugin updates.
    pub failed_plugins: Vec<(String, String)>,
    /// The plugin update step in progress.
    pub plugin_progress: Option<plugins::PluginProgress>,
    /// Names of actions in flight on the current connection (e.g. `invite`,
    /// `key:xai`); a connect or disconnect clears them.
    pub pending: std::collections::HashSet<String>,
    /// Session id -> MCP servers it had to leave out (sign-in notice).
    pub(super) skipped_mcp: HashMap<String, Vec<mcp_notice::SkippedMcp>>,
    /// Session id -> resume authority for re-attaching its pending questions
    /// after a reconnect (`querymt/elicitation/recoveryAuthority`).
    pub(super) resume_authorities: HashMap<String, String>,
}

/// Direct children of one session, loaded on demand.
#[derive(Clone, Debug, Default)]
pub struct ChildList {
    pub sessions: Vec<SessionSummary>,
    pub loading: bool,
    pub loaded: bool,
    pub error: Option<String>,
}

impl AgentRuntime {
    /// How a mesh peer is shown: its node label when known (now or earlier
    /// in this app run), else its short ID. The one place peer names are made.
    pub fn peer_name(&self, id: &str) -> String {
        self.mesh_state
            .mesh_nodes
            .iter()
            .find(|n| n.id == id && known_name(&n.label).is_some())
            .map(|n| n.label.clone())
            .or_else(|| self.mesh_state.peer_labels.get(id).cloned())
            .unwrap_or_else(|| crate::util::short_peer(id))
    }

    /// Keep the names the mesh list gives its nodes, for when they go
    /// offline.
    pub(super) fn remember_peer_labels(&mut self) {
        for n in self
            .mesh_state
            .mesh_nodes
            .iter()
            .filter(|n| known_name(&n.label).is_some())
        {
            self.mesh_state
                .peer_labels
                .insert(n.id.clone(), n.label.clone());
        }
    }

    /// Models served by a mesh node without a `node_label` take the node's
    /// name from the mesh list.
    pub(super) fn name_model_nodes(&mut self) {
        let names: Vec<Option<String>> = self
            .models_state
            .models
            .iter()
            .map(|m| {
                let labelled = m
                    .raw
                    .get("node_label")
                    .and_then(Value::as_str)
                    .is_some_and(|l| !l.trim().is_empty());
                m.node_id
                    .as_deref()
                    .filter(|_| !labelled)
                    .map(|id| self.peer_name(id))
            })
            .collect();
        for (m, name) in self.models_state.models.iter_mut().zip(names) {
            if let Some(name) = name {
                m.node = Some(name);
            }
        }
    }

    pub(super) fn set_models(&mut self, models: Vec<Model>) {
        self.models_state.models = models;
        self.name_model_nodes();
    }

    /// Takes a models answer: the list and the providers that failed to
    /// list theirs. A provider failure is logged when it is new or changed.
    fn apply_models(&mut self, models: ModelsAnswer) {
        for (provider, error) in &models.errors {
            if self.models_state.model_errors.get(provider) != Some(error) {
                self.log_warn(format!("Could not list {provider} models: {error}"));
            }
        }
        self.models_state.model_errors = models.errors;
        self.set_models(models.models);
    }

    /// Starts a models read. It is pending (a `models/changed` meanwhile is
    /// queued) until [`Self::end_models_read`], after its `modelInfo`.
    pub(super) fn begin_models_read(&mut self) -> u64 {
        self.models_state.models_read_started += 1;
        self.pending.insert("models".into());
        self.models_state.models_reload_queued = false;
        self.models_state.models_read_started
    }

    /// Takes the answer of `read` unless a later read's is already shown
    /// (its list and its provider errors).
    pub(super) fn apply_models_read(&mut self, read: u64, models: ModelsAnswer) {
        if read < self.models_state.models_read_applied {
            return;
        }
        self.models_state.models_read_applied = read;
        self.apply_models(models);
    }

    /// `read` is done; models stay pending while a later read runs.
    pub(super) fn end_models_read(&mut self, read: u64) {
        if read == self.models_state.models_read_started {
            self.pending.remove("models");
        }
    }

    /// Every loaded copy of a session: the catalog row and nested child rows.
    pub(super) fn sessions_mut<'a>(
        &'a mut self,
        session_id: &'a str,
    ) -> impl Iterator<Item = &'a mut SessionSummary> + 'a {
        self.catalog
            .sessions
            .iter_mut()
            .chain(
                self.catalog
                    .children
                    .values_mut()
                    .flat_map(|c| c.sessions.iter_mut()),
            )
            .filter(move |s| s.id == session_id)
    }

    pub(super) fn begin_session_action(&mut self, session_id: &str) {
        self.catalog.session_pending.insert(session_id.to_string());
        self.catalog.session_errors.remove(session_id);
    }

    pub(super) fn end_session_action(&mut self, session_id: &str, error: Option<String>) {
        self.catalog.session_pending.remove(session_id);
        if let Some(error) = error {
            self.log_error(error.clone());
            self.catalog
                .session_errors
                .insert(session_id.to_string(), error);
        }
    }

    /// Note something about this agent in its log.
    pub(super) fn log(&mut self, line: impl Into<String>) {
        self.log_at(agent_log::Level::Info, line.into());
    }

    /// A request or capability that did not work; the agent still runs.
    pub(super) fn log_warn(&mut self, line: impl Into<String>) {
        self.log_at(agent_log::Level::Warn, line.into());
    }

    pub(super) fn log_error(&mut self, line: impl Into<String>) {
        self.log_at(agent_log::Level::Error, line.into());
    }

    fn log_at(&mut self, level: agent_log::Level, line: String) {
        #[cfg(not(target_family = "wasm"))]
        if std::env::var_os("QMT_DEBUG").is_some() {
            eprintln!("[agent] {line}");
        }
        self.connection.log.push_app(level, line);
    }

    /// One stderr line of the agent process.
    pub(super) fn log_agent(&mut self, line: &str) {
        #[cfg(not(target_family = "wasm"))]
        if std::env::var_os("QMT_DEBUG").is_some() {
            eprintln!("[agent stderr] {line}");
        }
        self.connection.log.push_agent(line);
    }

    pub fn is_connected(&self) -> bool {
        self.connection.state == ConnState::Connected
    }

    /// `querymt_control_version` reported by `_querymt/capabilities`.
    pub fn control_version(&self) -> Option<u64> {
        self.connection
            .capabilities
            .as_ref()?
            .get("querymt_control_version")?
            .as_u64()
    }

    /// Enabled flags of a capabilities object, e.g. `transport` or `features`.
    pub fn capability_flags(&self, group: &str) -> Vec<String> {
        let Some(Value::Object(map)) = self
            .connection
            .capabilities
            .as_ref()
            .and_then(|c| c.get(group))
        else {
            return vec![];
        };
        map.iter()
            .filter(|(_, v)| v.as_bool() == Some(true))
            .map(|(k, _)| k.replace('_', " "))
            .collect()
    }

    /// Whether `_querymt/capabilities` lists a logical method (`querymt/session/steer`).
    pub fn supports_method(&self, method: &str) -> bool {
        self.connection
            .capabilities
            .as_ref()
            .and_then(|c| c.get("methods"))
            .and_then(Value::as_array)
            .is_some_and(|m| m.iter().any(|v| v.as_str() == Some(method)))
    }

    pub fn feature(&self, name: &str) -> bool {
        self.connection
            .capabilities
            .as_ref()
            .and_then(|c| c.get("features")?.get(name))
            .and_then(Value::as_bool)
            == Some(true)
    }

    /// Resolve / archive are available (desktop `supportsSessionLifecycle`).
    pub fn can_set_lifecycle(&self) -> bool {
        self.is_connected()
            && self.feature("session_lifecycle")
            && self.supports_method("querymt/session/setLifecycle")
    }

    /// Pinning is available (desktop `supportsSessionPins`).
    pub fn can_pin(&self) -> bool {
        self.is_connected() && self.supports_method("querymt/session/setPinned")
    }

    /// The agent can take input mid-turn (steer / queue), like the desktop app checks.
    pub fn can_control_run(&self) -> bool {
        self.feature("steering")
            && self.supports_method("querymt/session/steer")
            && self.supports_method("querymt/session/queue")
            && self.supports_method("querymt/session/runtimeState")
    }

    /// `session/resume` replaces the client MCP servers of a running session
    /// (`features.session_mcp_replace`). Without it the app offers no MCP
    /// attachment, and an older agent would ignore the servers of a resume.
    pub fn can_replace_session_mcp(&self) -> bool {
        self.feature("session_mcp_replace")
    }

    pub fn method_count(&self) -> usize {
        self.connection
            .capabilities
            .as_ref()
            .and_then(|c| c.get("methods"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
    }
}

#[cfg(test)]
mod tests;
