//! Agents store: configured agents, their live ACP connections, and the data
//! the Start and Agents pages read (capabilities, models, sessions, mesh).
//!
//! Mirrors `querymt-desktop/src/lib/stores/agents.svelte.ts` at the scope of
//! those two pages. Views observe the entity and re-render on `cx.notify()`.

pub(crate) mod accounts;
pub(crate) mod agent_log;
pub(crate) mod automations;
pub(crate) mod delegates;
mod devtools;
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
pub(crate) mod recipes;
pub(crate) mod remote_usage;
pub(crate) mod request_help;
pub(crate) mod setup;
pub(crate) mod sidebar;
mod titles;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod updates;
pub(crate) mod usage_data;
pub(crate) mod worktree;

mod auth;
mod catalog;
mod connection;
mod hub;
mod invites;
mod models;
#[cfg(test)]
mod open_tests;
mod persist;
mod prefs;
mod references;
mod requests;
mod runtime;
#[cfg(test)]
mod test_support;
mod types;
mod wire;
use catalog::{CATALOG_PAGES, fetch_session_page, fetch_session_pages, merge_sessions, root_scope};
#[cfg(test)]
use connection::load_details;
use hub::OpenSessions;
pub use launch::LaunchState;
pub(crate) use models::HYDRATE_BYTES;
#[cfg(test)]
use models::parse_models;
use models::{ModelsAnswer, ModelsRead, fetch_models};
#[cfg(not(target_family = "wasm"))]
use persist::LOCAL_QMTCODE_ID;
#[cfg(test)]
use persist::Persisted;
use persist::{load_persisted, save_persisted, seed_configs, startup_state};
#[cfg(not(target_family = "wasm"))]
pub use persist::{persisted_quick_prefs, persisted_telemetry};
pub use prefs::{
    AppearanceVersion, DiffLayout, ImageSendMode, LAUNCH_MODES, LAUNCH_REASONING, Prefs,
    SendShortcut,
};
#[cfg(any(test, not(target_family = "wasm")))]
pub use prefs::{PickerLayout, QuickPosition, QuickPrefs};
use references::DelegateReferences;
pub use requests::{
    FieldDraft, FieldKind, FieldOption, FormField, PendingRequest, RequestKind, RequestStatus,
};
use requests::{parse_request, recover_elicitations, supports_elicitation_recovery};
pub use runtime::{AgentRuntime, ConnState, OAuthFlow};
#[cfg(test)]
use test_support::next_request;
use types::agent::same_endpoint;
pub use types::agent::{AgentConfig, Endpoint, normalize_address};
pub use types::mesh::{MeshInvite, MeshNode, MeshScope, MeshStatus};
pub use types::model::{Model, find_model, find_model_exact, model_key};
pub use types::provider::{DEFAULT_PROFILE, Profile, ProviderAuth};
use types::provider::{parse_auth_status, parse_profiles, parse_provider_errors};
pub use types::session::{Attachment, RemoteOwner, SessionSummary, Worktree};
use wire::{apply_option_value, config_options, find_option, str_at, strs, update_options};
pub(crate) use wire::{json_size, load_error_report, prompt_content};

use std::{collections::HashMap, rc::Rc, time::Duration};

use gpui_kit::{
    App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, Image, ImageFormat,
    Subscription, Task, WeakEntity,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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
    pub configs: Vec<AgentConfig>,
    pub prefs: Prefs,
    pub launch: LaunchState,
    /// Saved MCP servers and what is attached to each session.
    pub(crate) mcp: mcp_servers::McpServers,
    /// The attach flows and cached tool inventories of open sessions.
    pub(crate) mcp_live: mcp_session::McpLive,
    /// The sessions open in the app (design D1).
    open_sessions: OpenSessions,
    /// Permission and input requests waiting for the user (the Inbox).
    pub requests: Vec<PendingRequest>,
    runtime: HashMap<String, AgentRuntime>,
    /// This start is a fresh install (or follows Reset app data), and setup
    /// was not finished or skipped yet.
    pub first_run: bool,
    /// Sidebar lists: sessions already seen this run.
    sidebar: sidebar::SidebarState,
    /// Slash commands advertised for sessions that have no view yet, until
    /// a view takes them (design D3).
    early_commands: early_commands::EarlyCommands,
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
        save_persisted(&self.persisted());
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
        self.runtime.get(id).map_or(&[], |r| &r.profiles)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_errors_are_read_from_the_meta() {
        let errors = parse_provider_errors(&json!({
            "meta": { "provider_errors": { "a": "boom", "b": 3 } }
        }));
        assert_eq!(errors.len(), 1, "non-text errors are ignored");
        assert_eq!(errors["a"], "boom");
        assert!(parse_provider_errors(&json!({ "models": [] })).is_empty());
    }

    #[test]
    fn mesh_models_name_their_node_like_the_mesh_page() {
        const PEER_A: &str = "12D3KooWExamplePeerIdForTests000000000000000000001";
        let mut rt = AgentRuntime::default();
        // No `node_label` (as an older peer sends): never the raw ID.
        rt.set_models(parse_models(&json!({ "models": [
            { "id": "codex/gpt-6.2-sol", "provider": "codex", "node_id": PEER_A },
            { "id": "codex/gpt-6.2-astra", "provider": "codex", "node_id": "n2", "node_label": "peer-b" },
        ] })));
        assert_eq!(
            rt.models[0].node.as_deref(),
            Some("12D3KooWExam\u{2026}00000001")
        );
        // The mesh list knows its name: used once it arrives.
        rt.mesh_nodes = vec![MeshNode {
            id: PEER_A.into(),
            label: "peer-a".into(),
            active_sessions: 0,
            capabilities: Vec::new(),
            transport: String::new(),
        }];
        rt.name_model_nodes();
        assert_eq!(rt.models[0].node.as_deref(), Some("peer-a"));
        assert_eq!(
            rt.models[1].node.as_deref(),
            Some("peer-b"),
            "the catalog's label wins"
        );
        // A peer that went offline keeps the name it had; a blank label is
        // not remembered as one.
        rt.mesh_nodes.push(MeshNode {
            id: "12D3KooWExamplePeerIdForTests000000000000000000003".into(),
            label: "  ".into(),
            active_sessions: 0,
            capabilities: Vec::new(),
            transport: String::new(),
        });
        rt.remember_peer_labels();
        rt.mesh_nodes.clear();
        assert_eq!(rt.peer_labels.len(), 1);
        assert_eq!(rt.peer_name(PEER_A), "peer-a");
        assert_eq!(
            rt.peer_name("12D3KooWExamplePeerIdForTests000000000000000000002"),
            "12D3KooWExam\u{2026}00000002"
        );
    }

    #[test]
    fn session_list_entry_reads_relations_worktree_remote_and_status() {
        let entry = json!({
            "sessionId": "s1", "cwd": "/w/checkout", "title": "T", "updatedAt": "2026-11-07T23:26:14Z",
            "_meta": {
                "parentSessionId": "p1", "forkOrigin": "user", "forkCount": 2, "hasChildren": true,
                "messageCount": 5, "hasErrors": true,
                "location": "remote", "nodeId": "12D3KooWExamplePeerIdForTests000000000000000000001", "nodeLabel": "", "connectionState": "disconnected",
                "runtimeStatus": { "phase": "idle", "observation": { "availability": "unavailable" } },
                "querymt": {
                    "lifecycle": { "session_id": "s1", "resolved": true, "archived": false },
                    "pin": { "pinned": true, "pinned_at": "x" },
                    "workspace": { "workspaceId": "w", "branch": "feat", "sourceCwd": "/w/repo", "lifecycle": "failed" }
                }
            }
        });
        let s = SessionSummary::from_list_entry("a", &entry);
        assert!(!s.root && s.parent.as_deref() == Some("p1"));
        assert_eq!((s.fork_count, s.has_children, s.messages), (2, true, 5));
        assert!(s.has_errors && s.pinned && s.resolved && !s.open && s.lifecycle_known);
        // Unobservable runtime is unknown, never running.
        assert!(s.status_unknown() && !s.running());
        assert_eq!(s.group_cwd(), "/w/repo");
        assert!(!s.worktree.as_ref().unwrap().usable());
        let remote = s.remote.unwrap();
        assert!(!remote.connected);
        // No label: the short peer ID, as everywhere.
        assert_eq!(remote.name(), "12D3KooWExam\u{2026}00000001");

        let bare = SessionSummary::from_list_entry("a", &json!({ "sessionId": "s2", "cwd": "/w" }));
        assert!(bare.root && !bare.lifecycle_known && bare.status_unknown());
        assert_eq!(bare.group_cwd(), "/w");
        let live = json!({ "sessionId": "s3", "_meta": { "runtimeStatus": { "phase": "tools" } } });
        assert!(SessionSummary::from_list_entry("a", &live).running());
    }

    #[test]
    fn new_session_params_send_only_non_default_profiles() {
        use launch::{WorktreeMode, new_session_params};
        let plain = new_session_params("/w", DEFAULT_PROFILE, WorktreeMode::Local, Vec::new());
        assert_eq!(plain, json!({ "cwd": "/w", "mcpServers": [] }));
        let bound = new_session_params("/w", "review", WorktreeMode::Local, Vec::new());
        assert_eq!(
            bound.pointer("/_meta/querymt/profile_id"),
            Some(&json!("review"))
        );
    }

    #[test]
    fn send_shortcut_decides_which_enter_sends() {
        assert!(SendShortcut::Enter.submits(false, false));
        assert!(!SendShortcut::Enter.submits(true, false));
        assert!(SendShortcut::ShiftEnter.submits(true, false));
        assert!(!SendShortcut::ShiftEnter.submits(false, false));
        assert!(SendShortcut::SecondaryEnter.submits(false, true));
        assert!(!SendShortcut::SecondaryEnter.submits(false, false));
    }

    // ---- models per mode (change `gpui-mode-models`) ----

    #[test]
    fn old_prefs_load_with_quick_defaults() {
        // Saved before the quick panel existed.
        let prefs: Prefs = serde_json::from_str(r#"{"dark":true,"primary_agent":"a"}"#).unwrap();
        assert_eq!(prefs.quick, QuickPrefs::default());
        assert!(!prefs.quick.enabled);
        assert!(prefs.quick.shortcut.is_empty());
        // Settings saved before the picker had layouts open in the list.
        assert_eq!(prefs.quick.picker_layout, PickerLayout::List);
        let before_layouts: Prefs = serde_json::from_str(
            r#"{"dark":null,"primary_agent":null,"quick":{"enabled":true,"shortcut":"alt+KeyK"}}"#,
        )
        .unwrap();
        assert_eq!(before_layouts.quick.picker_layout, PickerLayout::List);
        // A saved choice survives a round trip.
        let json = serde_json::to_string(&Prefs {
            quick: QuickPrefs {
                enabled: true,
                shortcut: "alt+KeyK".into(),
                picker_layout: PickerLayout::Grid,
                positions: [(
                    "display-1".to_string(),
                    QuickPosition {
                        left: 10,
                        top: 20,
                        bottom: 84,
                    },
                )]
                .into(),
            },
            ..prefs
        })
        .unwrap();
        assert!(json.contains(r#""picker_layout":"grid""#));
        let back: Prefs = serde_json::from_str(&json).unwrap();
        assert!(back.quick.enabled);
        assert_eq!(back.quick.shortcut, "alt+KeyK");
        assert_eq!(back.quick.picker_layout, PickerLayout::Grid);
        // A place left on a display survives a restart.
        assert_eq!(back.quick.positions["display-1"].bottom, 84);
        // A partial `quick` object fills in the rest.
        let partial: Prefs =
            serde_json::from_str(r#"{"dark":null,"primary_agent":null,"quick":{"enabled":true}}"#)
                .unwrap();
        assert!(partial.quick.enabled && partial.quick.shortcut.is_empty());
    }

    #[test]
    fn prefs_without_image_mode_default_to_native_images() {
        let prefs: Prefs = serde_json::from_str(r#"{"dark":null,"primary_agent":null}"#).unwrap();
        assert_eq!(prefs.image_send_mode, ImageSendMode::Image);
        let json = serde_json::to_string(&Prefs {
            image_send_mode: ImageSendMode::Resource,
            ..prefs
        })
        .unwrap();
        assert!(json.contains(r#""image_send_mode":"resource""#));
    }
}
