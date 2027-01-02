//! Agents store: configured agents, their live ACP connections, and the data
//! the Start and Agents pages read (capabilities, models, sessions, mesh).
//!
//! Mirrors `querymt-desktop/src/lib/stores/agents.svelte.ts` at the scope of
//! those two pages. Views observe the entity and re-render on `cx.notify()`.

pub(crate) mod accounts;
pub(crate) mod agent_log;
pub(crate) mod automations;
pub(crate) mod btw;
pub(crate) mod delegates;
mod devtools;
pub(crate) mod drafts;
mod early_commands;
pub(crate) mod fork;
pub(crate) mod launch;
pub(crate) mod mcp_notice;
pub(crate) mod mcp_secrets;
pub(crate) mod mcp_servers;
pub(crate) mod mcp_session;
pub(crate) mod mcp_tools;
pub(crate) mod mesh_access;
pub(crate) mod mesh_join;
mod mesh_live;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod mesh_toggle;
mod pins;
mod plans;
pub(crate) mod plugins;
mod quotes;
pub(crate) mod recipe_settings;
pub(crate) mod recipes;
pub(crate) mod remote_usage;
pub(crate) mod request_help;
pub(crate) mod setup;
pub(crate) mod sidebar;
pub(crate) mod titles;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod updates;
pub(crate) mod usage_data;
pub(crate) mod worktree;

mod auth;
mod catalog;
mod connection;
mod hub;
mod invites;
pub(crate) mod model_sources;
pub(crate) mod models;
#[cfg(test)]
mod open_tests;
pub(crate) mod persist;
pub(crate) mod prefs;
mod references;
pub(crate) mod requests;
pub(crate) mod runtime;
#[cfg(test)]
mod test_support;
pub(crate) mod types;
pub(crate) mod wire;
use catalog::{
    CATALOG_PAGES, fetch_session_page, fetch_session_pages, merge_sessions, open_forks_scope,
    root_scope,
};
#[cfg(test)]
use connection::load_details;
use hub::OpenSessions;
use launch::LaunchState;
#[cfg(test)]
use models::parse_models;
use models::{ModelsAnswer, ModelsRead, fetch_models};
#[cfg(not(target_family = "wasm"))]
use persist::LOCAL_QMTCODE_ID;
#[cfg(test)]
use persist::Persisted;
use persist::{load_persisted, save_persisted, seed_configs, startup_state};
#[cfg(any(test, not(target_family = "wasm")))]
use prefs::QuickPrefs;
use prefs::{AppearanceVersion, ImageSendMode};
pub use prefs::{DiffLayout, Prefs};
use references::DelegateReferences;
use requests::{FieldKind, FormField, PendingRequest, RequestKind, Requests};
use requests::{parse_request, recover_elicitations, supports_elicitation_recovery};
use runtime::OAuthFlow;
pub use runtime::{AgentRuntime, ConnState};
#[cfg(test)]
use runtime::{AuthState, Catalog, Connection, MeshState, ModelsState};
#[cfg(test)]
use test_support::next_request;
use types::agent::normalize_address;
use types::agent::same_endpoint;
pub use types::agent::{AgentConfig, Endpoint};
pub use types::mesh::MeshStatus;
use types::mesh::{MeshInvite, MeshNode, MeshScope};
pub use types::model::Model;
use types::model::{find_model, find_model_exact, model_key};
pub use types::provider::ProviderAuth;
use types::provider::{DEFAULT_PROFILE, Profile};
use types::provider::{parse_auth_status, parse_profiles, parse_provider_errors};
use types::session::Worktree;
pub use types::session::{Attachment, RemoteOwner, SessionSummary};
use wire::prompt_content;
use wire::{apply_option_value, config_options, find_option, str_at, strs, update_options};

use gpui_kit::{
    App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, Image, ImageFormat,
    Subscription, Task, WeakEntity,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashMap, rc::Rc, time::Duration};
use tracing::Instrument as _;

use crate::rpc::{Incoming, RpcClient};
use crate::session::open::{
    Delivery, Link, OpenSession, OpenSessionEvent, SessionCaps, SessionKey, SessionRef,
};
use crate::session::{ListedPlan, SessionView};
use crate::transport::{self, Inbound, Target};
use crate::util::now_ms;

// ---------------------------------------------------------------------------
// Config

fn slug(name: &str) -> String {
    let base: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("{}-{}", base.trim_matches('-'), now_ms() as u64)
}

// ---------------------------------------------------------------------------
// Runtime data

/// Delay before queued session inputs are applied as one batch (about half a
/// frame at 60 Hz).
pub(crate) const SESSION_FLUSH_MS: u64 = 8;

/// Runtime phases in which the session is doing work.
const ACTIVE_PHASES: [&str; 7] = [
    "starting",
    "model",
    "tools",
    "waiting",
    "closing",
    "cancel_requested",
    // Optimistic placeholder for a session this app just launched.
    "running",
];

// ---------------------------------------------------------------------------
// Persistence

// ---------------------------------------------------------------------------
// Store

/// What the store tells every surface that shows sessions.
#[derive(Clone, Debug)]
pub(crate) enum StoreEvent {
    /// A session was made from `from` (a fork, a worktree). A surface that
    /// shows `from` may switch to `child`.
    Spawned { from: SessionKey, child: SessionRef },
    /// The agent deleted this session.
    Deleted(SessionKey),
}

impl EventEmitter<StoreEvent> for AgentsStore {}

pub struct AgentsStore {
    configs: Vec<AgentConfig>,
    prefs: Prefs,
    launch: LaunchState,
    /// Saved MCP servers and what is attached to each session.
    pub(crate) mcp: mcp_servers::McpServers,
    /// The attach flows and cached tool inventories of open sessions.
    pub(crate) mcp_live: mcp_session::McpLive,
    /// The sessions open in the app (design D1).
    open_sessions: OpenSessions,
    /// Permission and input requests waiting for the user (the Inbox).
    requests: Requests,
    runtime: HashMap<String, AgentRuntime>,
    /// This start is a fresh install (or follows Reset app data), and setup
    /// was not finished or skipped yet.
    pub first_run: bool,
    /// Sidebar lists: sessions already seen this run.
    sidebar: sidebar::SidebarState,
    /// Slash commands advertised for sessions that have no view yet, until
    /// a view takes them (design D3).
    early_commands: early_commands::EarlyCommands,
    /// Quotes of agent replies waiting for each session's next prompt.
    quotes: quotes::Quotes,
    /// What is written for each session and not sent yet.
    drafts: drafts::Drafts,
    btw: btw::SideQuestions,
    /// Self-update: what the last check found and the schedule (native only).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) updates: updates::Updates,
    /// Mesh switch of the bundled agent: whether there is one, and the
    /// restart a switch is waiting on (native only).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) mesh_switch: mesh_toggle::MeshSwitch,
    /// The Join dialog's flow: an invite link, its preview, the steps of
    /// joining (change `redesign-gpui-mesh-page`).
    pub(crate) join: Option<mesh_join::JoinFlow>,
    /// `qmt://` links that arrived before any agent was connected, oldest
    /// first: the Join dialog opens with the first once one is, and the
    /// others wait in it as the next link.
    pub(crate) waiting_links: Vec<String>,
    /// Local agent processes that were disconnected and may still be running:
    /// kept here, not with the connection, until each has exited, so a start
    /// or an install can wait for them (native only).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) exiting: Vec<(String, transport::Exit)>,
}

impl AgentsStore {
    pub fn save(&self) {
        save_persisted(self.persisted());
    }

    // ---- state --------------------------------------------------------------
    // Read through these. Everything outside `store` changes the state through
    // the setters (`update_prefs`, `set_*`, `add_config`, …), which save and
    // notify; only tests and the film harness set it directly (design D9).

    pub fn prefs(&self) -> &Prefs {
        &self.prefs
    }

    pub fn configs(&self) -> &Vec<AgentConfig> {
        &self.configs
    }

    /// The start page's choices and the progress of a launch.
    pub fn launch_state(&self) -> &LaunchState {
        &self.launch
    }

    pub fn requests(&self) -> &Requests {
        &self.requests
    }

    #[cfg(test)]
    pub(crate) fn prefs_mut(&mut self) -> &mut Prefs {
        &mut self.prefs
    }

    #[cfg(test)]
    pub(crate) fn configs_mut(&mut self) -> &mut Vec<AgentConfig> {
        &mut self.configs
    }

    // ---- queries ------------------------------------------------------------

    pub fn config(&self, id: &str) -> Option<&AgentConfig> {
        self.configs.iter().find(|c| c.id == id)
    }

    pub fn runtime(&self, id: &str) -> Option<&AgentRuntime> {
        self.runtime.get(id)
    }

    pub fn connected_ids(&self) -> Vec<String> {
        self.configs
            .iter()
            .filter(|c| {
                self.runtime
                    .get(&c.id)
                    .is_some_and(AgentRuntime::is_connected)
            })
            .map(|c| c.id.clone())
            .collect()
    }

    /// Agent the Start page launches on: the preferred one if connected,
    /// otherwise the first connected agent.
    pub fn primary_agent(&self) -> Option<String> {
        self.primary_agent_id().map(str::to_owned)
    }

    pub fn profiles(&self, id: &str) -> &[Profile] {
        self.runtime.get(id).map_or(&[], |r| &r.auth_state.profiles)
    }

    // ---- config mutations ---------------------------------------------------

    pub fn add_config(
        &mut self,
        name: String,
        endpoint: Endpoint,
        cx: &mut Context<Self>,
    ) -> String {
        let id = slug(&name);
        self.configs.push(AgentConfig {
            id: id.clone(),
            name,
            endpoint,
            auto_start: true,
            host_managed: false,
        });
        self.save();
        self.connect(&id, cx);
        id
    }

    pub fn update_config(
        &mut self,
        id: &str,
        name: String,
        endpoint: Endpoint,
        cx: &mut Context<Self>,
    ) {
        let Some(config) = self.configs.iter_mut().find(|c| c.id == id) else {
            return;
        };
        let endpoint_changed = config.endpoint != endpoint;
        config.name = name;
        config.endpoint = endpoint;
        self.save();
        if endpoint_changed {
            self.connect(id, cx);
        }
        cx.notify();
    }

    pub fn toggle_auto_start(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(config) = self.configs.iter_mut().find(|c| c.id == id) {
            config.auto_start = !config.auto_start;
            self.save();
            cx.notify();
        }
    }

    // ---- extension calls (mesh, auth) --------------------------------------

    pub fn clear_action_error(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(rt) = self.runtime.get_mut(id) {
            rt.action_error = None;
            cx.notify();
        }
    }

    // ---- connection lifecycle ----------------------------------------------

    // ---- session launch -----------------------------------------------------

    // ---- session view -------------------------------------------------------

    /// Whether a mode change of the session is unconfirmed (its model
    /// control is busy until then).
    pub fn mode_change_pending(&self, view: &SessionView) -> bool {
        view.mode_change_pending()
    }

    // ---- inbox --------------------------------------------------------------

    /// The primary agent lets the user attach MCP servers to sessions
    /// (`features.session_mcp_replace`); Settings → Connectors shows "Your MCP
    /// servers" only then. Native builds only: the browser has no credential
    /// store.
    pub fn primary_can_attach_mcp(&self) -> bool {
        !cfg!(target_family = "wasm")
            && self
                .primary_agent()
                .and_then(|id| self.runtime.get(&id))
                .is_some_and(AgentRuntime::can_replace_session_mcp)
    }

    // ---- internals ----------------------------------------------------------
}

// ---------------------------------------------------------------------------
// Session config helpers
