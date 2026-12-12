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

#[cfg(test)]
mod open_tests;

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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Endpoint {
    /// Local process speaking ACP over stdio (native only).
    Process { command: String },
    /// `host:port` of an ACP WebSocket server (`/acp/ws`).
    WebSocket { address: String, secure: bool },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentConfig {
    pub id: String,
    pub name: String,
    pub endpoint: Endpoint,
    pub auto_start: bool,
    /// The server that serves this web UI. It cannot be edited or deleted.
    #[serde(default)]
    pub host_managed: bool,
}

impl AgentConfig {
    pub fn is_websocket(&self) -> bool {
        matches!(self.endpoint, Endpoint::WebSocket { .. })
    }

    pub fn endpoint_label(&self) -> String {
        match &self.endpoint {
            Endpoint::Process { command } => command.clone(),
            Endpoint::WebSocket {
                address,
                secure: true,
            } => format!("wss://{address}"),
            Endpoint::WebSocket { address, .. } => address.clone(),
        }
    }

    pub fn transport_label(&self) -> &'static str {
        if self.is_websocket() {
            "WebSocket endpoint"
        } else {
            "Local process"
        }
    }

    /// What to connect to. `telemetry`: whether a local agent process may
    /// report to QueryMT (it is started with `QMT_NO_TELEMETRY=1` when not).
    fn target(&self, telemetry: bool) -> Target {
        match &self.endpoint {
            Endpoint::Process { command } => Target::Command {
                command_line: command.clone(),
                telemetry,
            },
            Endpoint::WebSocket { address, secure } => Target::WebSocket(format!(
                "{}://{address}/acp/ws",
                if *secure { "wss" } else { "ws" }
            )),
        }
    }
}

/// Port of `normalizeAcpWebSocketEndpoint`: accepts `host:port`, `ws://host:port`,
/// `wss://host:port/acp/ws`, … and returns `(host:port, secure)`.
pub fn normalize_address(input: &str) -> Result<(String, bool), String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Enter a server address as host:port.".into());
    }
    let (rest, secure) = if let Some(rest) = trimmed.strip_prefix("wss://") {
        (rest, true)
    } else if let Some(rest) = trimmed.strip_prefix("ws://") {
        (rest, false)
    } else if trimmed.contains("://") {
        return Err("Enter a server address as host:port.".into());
    } else {
        (trimmed, false)
    };
    if rest.contains('@') {
        return Err("Server addresses must not contain credentials.".into());
    }
    if rest.contains('?') || rest.contains('#') {
        return Err("Server addresses must not contain query parameters or fragments.".into());
    }
    let (host, path) = match rest.find('/') {
        Some(ix) => (&rest[..ix], &rest[ix..]),
        None => (rest, ""),
    };
    if !matches!(path, "" | "/" | "/ws" | "/acp/ws") {
        return Err("Enter only the server host and port.".into());
    }
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err("Enter a server address as host:port.".into());
    }
    Ok((host.to_string(), secure))
}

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

#[derive(Clone, Debug, PartialEq, Default)]
pub enum ConnState {
    #[default]
    Idle,
    Connecting,
    Connected,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Model {
    pub id: String,
    pub label: String,
    pub provider: String,
    /// Bare model name within the provider (`claude-opus-4`).
    pub model: String,
    /// Mesh node serving the model (`node_id`); `None`: the agent's own.
    pub node_id: Option<String>,
    /// Display name of that node: `node_label`, else the mesh node's label,
    /// else its short ID (`util::short_peer`).
    pub node: Option<String>,
    /// Context window in tokens (`_querymt/modelInfo`), when known.
    pub context: Option<u64>,
    /// Known input modalities (`text`, `image`, `pdf`, …); empty when unknown.
    pub modalities: Vec<String>,
    pub(crate) raw: Value,
}

/// Selection key of a model (desktop `getModelSelectionKey`): its id, or for
/// a model served by a mesh node, id and node, so the same model on several
/// machines stays distinct.
pub fn model_key(id: &str, node_id: Option<&str>) -> String {
    match node_id {
        Some(node) => format!("{REMOTE_MODEL_KEY}{}", json!([id, node])),
        None => id.to_string(),
    }
}

/// Delay before queued session inputs are applied as one batch (about half a
/// frame at 60 Hz).
pub(crate) const SESSION_FLUSH_MS: u64 = 8;
/// A load response larger than this is decoded off the UI thread (native).
pub(crate) const HYDRATE_BYTES: usize = 256 * 1024;

const REMOTE_MODEL_KEY: &str = "querymt:model:";

/// The model of `models` whose selection key is exactly `key`: a bare id
/// names the agent's own model only, never a mesh node's copy. For lists
/// written with selection keys (the mode histories, a session's memory).
pub fn find_model_exact<'a>(models: &'a [Model], key: &str) -> Option<&'a Model> {
    models.iter().find(|m| m.key() == key)
}

/// The model of `models` a selection key names (desktop
/// `findModelBySelectionKey`). A bare id saved before keys carried the node
/// prefers the agent's own model.
pub fn find_model<'a>(models: &'a [Model], key: &str) -> Option<&'a Model> {
    find_model_exact(models, key).or_else(|| {
        let mut same = models.iter().filter(|m| m.id == key);
        let first = same.next()?;
        Some(
            std::iter::once(first)
                .chain(same)
                .find(|m| m.node_id.is_none())
                .unwrap_or(first),
        )
    })
}

impl Model {
    pub fn key(&self) -> String {
        model_key(&self.id, self.node_id.as_deref())
    }

    /// `label from provider on node` (desktop `modelSelectionTooltip`).
    pub fn describe(&self) -> String {
        match &self.node {
            Some(node) => format!("{} from {} on {node}", self.label, self.provider),
            None => format!("{} from {}", self.label, self.provider),
        }
    }

    /// `1M` / `200K` style context size, or `UNK`.
    pub fn context_short(&self) -> String {
        match self.context {
            Some(t) if t >= 1_000_000 => format!("{}M", (t as f64 / 1_000_000.).round()),
            Some(t) if t >= 1_000 => format!("{}K", (t as f64 / 1_000.).round()),
            Some(t) => t.to_string(),
            None => "UNK".into(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SessionSummary {
    pub agent_id: String,
    pub id: String,
    pub cwd: String,
    pub title: String,
    pub updated_at: String,
    /// `runtimeStatus.phase`; `unknown` when the agent could not observe it.
    pub phase: String,
    pub root: bool,
    /// Neither resolved nor archived (also when the agent reports no lifecycle).
    pub open: bool,
    pub resolved: bool,
    pub archived: bool,
    /// The agent reported resolved/archived state; without it the session
    /// belongs to no lifecycle view but All.
    pub lifecycle_known: bool,
    pub pinned: bool,
    pub messages: u64,
    /// The last turn finished with an error.
    pub has_errors: bool,
    pub parent: Option<String>,
    /// `user`, `delegation`, `worktree`, …
    pub fork_origin: Option<String>,
    pub fork_count: u64,
    pub has_children: bool,
    pub worktree: Option<Worktree>,
    pub remote: Option<RemoteOwner>,
    /// `items` plans from `_meta["querymt/plans"]`, kept current by
    /// `querymt/session/plansChanged`. Empty for agents that send none.
    pub plans: Vec<ListedPlan>,
}

/// Managed Git worktree a session runs in (`_meta.querymt.workspace`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Worktree {
    pub branch: Option<String>,
    pub checkout_path: Option<String>,
    /// The project the worktree was created from; sessions group under it.
    pub source_cwd: Option<String>,
    pub baseline_mode: Option<String>,
    /// `ready` when usable; otherwise e.g. `failed`, `archived`.
    pub lifecycle: Option<String>,
    pub handed_off_to: Option<String>,
    /// Session that owns the checkout now (the successor after a handoff).
    pub owner_session_id: Option<String>,
}

impl Worktree {
    pub fn usable(&self) -> bool {
        self.lifecycle.as_deref().is_none_or(|l| l == "ready")
    }
}

/// A session owned by another mesh node.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RemoteOwner {
    pub node_id: String,
    pub label: Option<String>,
    pub connected: bool,
}

impl RemoteOwner {
    pub fn name(&self) -> String {
        self.label
            .clone()
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| crate::util::short_peer(&self.node_id))
    }
}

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

impl SessionSummary {
    pub fn running(&self) -> bool {
        ACTIVE_PHASES.contains(&self.phase.as_str())
    }

    /// The agent could not report whether the session is running.
    pub fn status_unknown(&self) -> bool {
        matches!(self.phase.as_str(), "" | "unknown")
    }

    /// Workspace the session is listed under: a worktree session belongs to
    /// the project it was created from, not its checkout.
    pub fn group_cwd(&self) -> &str {
        self.worktree
            .as_ref()
            .and_then(|w| w.source_cwd.as_deref())
            .filter(|c| !c.is_empty())
            .unwrap_or(&self.cwd)
    }

    /// Parse one `session/list` entry.
    pub fn from_list_entry(agent_id: &str, s: &Value) -> Self {
        let text = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or_default().to_string();
        let opt = |v: Option<&Value>| {
            v.and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let meta = s.get("_meta");
        let m = |k: &str| meta.and_then(|m| m.get(k));
        let p = |k: &str| meta.and_then(|m| m.pointer(k));
        let lifecycle = p("/querymt/lifecycle").filter(|l| {
            l.get("resolved").is_some_and(Value::is_boolean)
                && l.get("archived").is_some_and(Value::is_boolean)
        });
        let flag = |k: &str| {
            lifecycle
                .and_then(|l| l.get(k))
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        let (resolved, archived) = (flag("resolved"), flag("archived"));
        let phase = if p("/runtimeStatus/observation/availability").and_then(Value::as_str)
            == Some("unavailable")
        {
            "unknown".to_string()
        } else {
            text(p("/runtimeStatus/phase"))
        };
        let parent = opt(m("parentSessionId"));
        let worktree = p("/querymt/workspace")
            .filter(|w| w.get("workspaceId").is_some_and(|v| v.as_str().is_some()))
            .map(|w| Worktree {
                branch: opt(w.get("branch")),
                checkout_path: opt(w.get("checkoutPath")),
                source_cwd: opt(w.get("sourceCwd")),
                baseline_mode: opt(w.get("baselineMode")),
                lifecycle: opt(w.get("lifecycle")),
                handed_off_to: opt(w.get("handedOffTo")),
                owner_session_id: opt(w.get("ownerSessionId")),
            });
        let remote = (text(m("location")) == "remote")
            .then(|| opt(m("nodeId")))
            .flatten()
            .map(|node_id| RemoteOwner {
                node_id,
                label: opt(m("nodeLabel")),
                connected: text(m("connectionState")) != "disconnected",
            });
        Self {
            agent_id: agent_id.to_string(),
            id: text(s.get("sessionId")),
            cwd: text(s.get("cwd")),
            title: text(s.get("title")),
            updated_at: text(s.get("updatedAt")),
            phase,
            root: parent.is_none(),
            open: !resolved && !archived,
            resolved,
            archived,
            lifecycle_known: lifecycle.is_some(),
            pinned: p("/querymt/pin/pinned").and_then(Value::as_bool) == Some(true),
            messages: m("messageCount").and_then(Value::as_u64).unwrap_or(0),
            has_errors: m("hasErrors").and_then(Value::as_bool) == Some(true),
            parent,
            fork_origin: opt(m("forkOrigin")),
            fork_count: m("forkCount").and_then(Value::as_u64).unwrap_or(0),
            has_children: m("hasChildren").and_then(Value::as_bool) == Some(true),
            worktree,
            remote,
            plans: ListedPlan::parse_all(m("querymt/plans")),
        }
    }

    pub fn display_title(&self) -> String {
        if self.title.trim().is_empty() {
            "Untitled session".into()
        } else {
            self.title.clone()
        }
    }

    /// `01a1b838-d3f2` style short id (first two UUID groups).
    pub fn short_id(&self) -> String {
        self.id.splitn(3, '-').take(2).collect::<Vec<_>>().join("-")
    }
}

/// A file attached to a new session's first prompt.
#[derive(Clone, Debug)]
pub struct Attachment {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    /// Base64 payload.
    pub data: String,
    /// Decoded image for thumbnails and the preview (images only).
    pub image: Option<std::sync::Arc<Image>>,
}

impl Attachment {
    pub fn from_bytes(id: String, name: String, mime: String, bytes: &[u8]) -> Self {
        use base64::Engine as _;
        let image = mime
            .starts_with("image/")
            .then(|| ImageFormat::from_mime_type(&mime))
            .flatten()
            .map(|format| std::sync::Arc::new(Image::from_bytes(format, bytes.to_vec())));
        Self {
            id,
            name,
            mime,
            size: bytes.len() as u64,
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
            image,
        }
    }

    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/")
    }
}

/// Launch modes offered on the Start page (same set as the Svelte app).
pub const LAUNCH_MODES: [(&str, &str, &str); 3] = [
    ("build", "Build", "Full read and write access."),
    ("plan", "Plan", "Inspect and plan without making changes."),
    ("review", "Review", "Review code without making changes."),
];

/// Reasoning effort choices for new sessions.
pub const LAUNCH_REASONING: [(&str, &str, &str); 5] = [
    ("auto", "Auto", "Use model-specific defaults."),
    ("low", "Low", "Minimal thinking and faster responses."),
    ("medium", "Medium", "Balanced thinking."),
    ("high", "High", "Thorough thinking."),
    ("max", "Max", "Deepest thinking and highest budget."),
];

#[derive(Clone, Debug, Default)]
pub struct MeshStatus {
    pub enabled: bool,
    pub peer_id: Option<String>,
    pub hostname: Option<String>,
    pub peers: u64,
    pub transport: Option<String>,
    /// Relay URL and whether it is connected.
    pub relays: Vec<(String, bool)>,
    /// The meshes this agent is in (`scopes` of `querymt/mesh/status`).
    pub scopes: Vec<MeshScope>,
}

/// One mesh of the agent's status. `Leave mesh` is offered on the joined
/// (`iroh`) ones.
#[derive(Clone, Debug, PartialEq)]
pub struct MeshScope {
    pub kind: String,
    pub id: String,
    /// A name the agent gave it, when it did.
    pub name: Option<String>,
    /// This agent's part in it (`member`, `host` or `both`), when the agent
    /// says: only a `member` mesh can be left.
    pub role: Option<String>,
}

#[derive(Clone, Debug)]
pub struct MeshNode {
    pub id: String,
    pub label: String,
    pub active_sessions: u64,
    pub capabilities: Vec<String>,
    pub transport: String,
}

#[derive(Clone, Debug)]
pub struct MeshInvite {
    pub id: String,
    pub mesh_name: Option<String>,
    pub expires_at: f64,
    pub max_uses: u64,
    pub uses_remaining: u64,
    pub status: String,
    #[allow(dead_code)]
    pub created_at: f64,
}

#[derive(Clone, Debug, Default)]
pub struct ProviderAuth {
    pub provider: String,
    pub display_name: String,
    pub oauth_status: Option<String>,
    pub has_stored_api_key: bool,
    pub has_env_api_key: bool,
    pub env_var_name: Option<String>,
    pub supports_oauth: bool,
    /// `oauth`, `api_key`, `env_var`; `None` is Auto.
    pub preferred_method: Option<String>,
    /// URL of an MCP server login's declaration (`mcp_url`): with it the
    /// server can be attached to sessions (a connector). Older agents leave
    /// it out.
    pub mcp_url: Option<String>,
    /// Profiles (ids) that declare this MCP server login: a session of one
    /// of them has the server already. Older agents leave it out.
    pub mcp_profiles: Vec<String>,
    /// The agent's own configuration declares this MCP server login.
    pub mcp_agent_config: bool,
}

/// Auth ids of MCP server logins: `mcp:<server>` (desktop `isMcpAuthId`).
const MCP_AUTH_PREFIX: &str = "mcp:";

impl ProviderAuth {
    /// An MCP server login, not a model provider.
    pub fn is_mcp(&self) -> bool {
        self.provider.starts_with(MCP_AUTH_PREFIX)
    }

    /// Server name of an MCP login (desktop `mcpServerOfAuthId`).
    pub fn mcp_server(&self) -> &str {
        self.provider
            .strip_prefix(MCP_AUTH_PREFIX)
            .unwrap_or(&self.provider)
    }
}

/// `_querymt/auth/status` entries split into model providers and MCP server
/// logins (desktop `splitAuthEntries`).
fn parse_auth_status(v: &Value) -> (Vec<ProviderAuth>, Vec<ProviderAuth>) {
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let flag = |p: &Value, k: &str| p.get(k).and_then(Value::as_bool).unwrap_or(false);
    v.get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let provider = text(p, "provider")?;
            Some(ProviderAuth {
                display_name: text(p, "display_name").unwrap_or_else(|| provider.clone()),
                provider,
                oauth_status: text(p, "oauth_status"),
                has_stored_api_key: flag(p, "has_stored_api_key"),
                has_env_api_key: flag(p, "has_env_api_key"),
                env_var_name: text(p, "env_var_name"),
                supports_oauth: flag(p, "supports_oauth"),
                preferred_method: text(p, "preferred_method"),
                mcp_url: text(p, "mcp_url").filter(|url| !url.is_empty()),
                mcp_profiles: p
                    .get("mcp_profiles")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|id| id.as_str().map(str::to_owned))
                    .collect(),
                mcp_agent_config: flag(p, "mcp_agent_config"),
            })
        })
        .partition(|p| !p.is_mcp())
}

/// Profile id that lets the agent use its active profile.
pub const DEFAULT_PROFILE: &str = "default";

/// `session/new` params; a non-default profile goes in `_meta.querymt.profile_id`.
/// Profiles of a `_querymt/profiles` response.
fn parse_profiles(v: &Value) -> Vec<Profile> {
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    v.get("profiles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let id = text(p, "id")?;
            Some(Profile {
                name: text(p, "name").unwrap_or_else(|| id.clone()),
                id,
                description: text(p, "description").unwrap_or_default(),
            })
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug)]
pub struct PermOption {
    pub id: String,
    pub name: String,
    pub kind: String,
}

/// JSON Schema type of an elicitation form field (the kinds ACP forms allow).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    String,
    Number,
    Integer,
    Boolean,
    Array,
}

/// One choice of a single- or multi-select field.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldOption {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug)]
pub struct FormField {
    pub key: String,
    pub label: String,
    pub description: Option<String>,
    pub kind: FieldKind,
    pub required: bool,
    /// Choices (`oneOf` / `enum`, or `items.anyOf` for arrays); empty for free input.
    pub options: Vec<FieldOption>,
    /// The agent accepts a typed answer instead of a listed option.
    pub allow_custom: bool,
    pub default: Option<Value>,
}

impl FormField {
    /// The schema default, else an empty value of the field's type.
    pub fn initial_value(&self) -> Value {
        if let Some(v) = &self.default {
            return v.clone();
        }
        match self.kind {
            FieldKind::Boolean => Value::Bool(false),
            FieldKind::Array => Value::Array(Vec::new()),
            _ => Value::from(""),
        }
    }
}

/// What the user entered for one field.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FieldDraft {
    pub value: Value,
    /// `Some` while "Custom answer…" is chosen.
    pub custom: Option<String>,
}

#[derive(Clone, Debug)]
pub enum RequestKind {
    Permission {
        /// Command / path preview of the tool call (may be empty).
        summary: String,
        options: Vec<PermOption>,
        /// An `accept_delegation_result` call: what it would merge. Its card
        /// shows that instead of `summary`.
        accept: Option<Box<crate::session::accept::AcceptAsk>>,
    },
    /// `fields` is empty for URL-mode requests and for forms that use field
    /// types this app cannot display (`unsupported`).
    Elicitation {
        fields: Vec<FormField>,
        url: Option<String>,
        unsupported: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum RequestStatus {
    Pending,
    /// Answered or retired; the text is what the card shows (`Submitted`, `Declined`, …).
    Resolved(String),
}

/// A button of a request card.
#[derive(Clone, Debug, PartialEq)]
pub struct RequestAction {
    pub id: String,
    pub label: String,
    pub primary: bool,
}

pub const RESOLVED_SUBMITTED: &str = "Submitted";
const RESOLVED_GONE: &str = "No longer pending";
/// Answered cards kept in the Inbox (the newest ones).
const MAX_RESOLVED_REQUESTS: usize = 50;

/// A permission or input request from an agent. It stays listed after it is
/// answered (resolved), like the desktop inbox.
#[derive(Clone, Debug)]
pub struct PendingRequest {
    /// Card identity: `agent:<querymt id>` when the agent gives one, so a
    /// re-delivered request (reconnect, rejected answer) lands on the same
    /// card and keeps its draft.
    pub key: String,
    pub agent_id: String,
    /// JSON-RPC id of the delivery that can still be answered.
    rpc_id: Option<Value>,
    pub session_id: Option<String>,
    /// QueryMT elicitation / interaction id: compared with the agent's pending
    /// set during recovery.
    identity: Option<String>,
    /// `key` survives a reconnect (identity or tool call based).
    stable: bool,
    pub received_ms: f64,
    pub title: String,
    pub detail: String,
    pub kind: RequestKind,
    pub status: RequestStatus,
    /// The connection dropped; the card waits for the agent to re-deliver it.
    pub offline: bool,
    pub error: Option<String>,
    /// Answered, and a re-delivery means the agent rejected the answer.
    awaiting_ack: bool,
    /// The agent rejected the answer (`validationFailed`); keep the error on re-delivery.
    rejected: bool,
    /// One entry per form field: the user's answer so far. Kept across
    /// re-deliveries, so a reconnect or a rejected answer loses nothing.
    pub drafts: Vec<FieldDraft>,
}

impl PendingRequest {
    pub fn is_pending(&self) -> bool {
        self.status == RequestStatus::Pending
    }

    /// Pending, connected and holding a delivery to answer.
    pub fn answerable(&self) -> bool {
        self.is_pending() && !self.offline && self.rpc_id.is_some()
    }

    pub fn is_elicitation(&self) -> bool {
        matches!(self.kind, RequestKind::Elicitation { .. })
    }

    pub fn submitted(&self) -> bool {
        self.status == RequestStatus::Resolved(RESOLVED_SUBMITTED.into())
    }

    pub fn fields(&self) -> &[FormField] {
        match &self.kind {
            RequestKind::Elicitation { fields, .. } => fields,
            RequestKind::Permission { .. } => &[],
        }
    }

    /// Buttons, as the desktop app: permission options, or Submit / Decline / Cancel.
    pub fn actions(&self) -> Vec<RequestAction> {
        let action = |id: &str, label: &str, primary: bool| RequestAction {
            id: id.into(),
            label: label.into(),
            primary,
        };
        match &self.kind {
            RequestKind::Permission {
                options, accept, ..
            } => {
                let primary = options
                    .iter()
                    .position(|o| o.kind == "allow_once")
                    .or_else(|| options.iter().position(|o| o.kind.starts_with("allow")));
                // An acceptance's buttons say what they do; "Allow for this
                // session" lets every later merge of the session run unasked.
                fn label(accept: bool, o: &PermOption) -> &str {
                    match (accept, o.kind.as_str()) {
                        (true, "allow_once") => "Accept",
                        (true, "allow_always") => "Accept all in this session",
                        (true, "reject_once" | "reject_always") => "Reject",
                        _ => o.name.as_str(),
                    }
                }
                options
                    .iter()
                    .enumerate()
                    .map(|(ix, o)| action(&o.id, label(accept.is_some(), o), Some(ix) == primary))
                    .collect()
            }
            RequestKind::Elicitation {
                unsupported: true, ..
            } => vec![
                action("decline", "Decline", false),
                action("cancel", "Cancel", false),
            ],
            RequestKind::Elicitation { url: Some(_), .. } => vec![
                action("accept", "Open flow", true),
                action("cancel", "Cancel", false),
            ],
            RequestKind::Elicitation { .. } => vec![
                action("accept", "Submit", true),
                action("decline", "Decline", false),
                action("cancel", "Cancel", false),
            ],
        }
    }
}

fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// `description` (or `_meta.querymt.description`, or the hoisted
/// `optionDescriptions` entry) when it says more than the label.
fn option_description(option: &Value, label: &str, fallback: Option<&str>) -> Option<String> {
    [
        str_at(option, "description"),
        option
            .pointer("/_meta/querymt/description")
            .and_then(Value::as_str),
        fallback,
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|d| !d.is_empty() && *d != label)
    .map(str::to_owned)
}

fn field_options(prop: &Value, hoisted: Option<&Value>) -> Vec<FieldOption> {
    let titled = |list: &Value| -> Vec<FieldOption> {
        list.as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| {
                let value = str_at(o, "const")?.to_string();
                let label = str_at(o, "title").unwrap_or(&value).to_string();
                let fallback = hoisted.and_then(|h| h.get(&value)).and_then(Value::as_str);
                Some(FieldOption {
                    description: option_description(o, &label, fallback),
                    value,
                    label,
                })
            })
            .collect()
    };
    let plain = |list: &Value, names: Option<&Value>| -> Vec<FieldOption> {
        list.as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(|(ix, v)| {
                let value = v.as_str()?.to_string();
                let label = names
                    .and_then(|n| n.get(ix))
                    .and_then(Value::as_str)
                    .unwrap_or(&value)
                    .to_string();
                Some(FieldOption {
                    value,
                    label,
                    description: None,
                })
            })
            .collect()
    };
    let source = match str_at(prop, "type") {
        Some("array") => prop.get("items").unwrap_or(&Value::Null),
        _ => prop,
    };
    for key in ["anyOf", "oneOf"] {
        if let Some(list) = source.get(key) {
            let options = titled(list);
            if !options.is_empty() {
                return options;
            }
        }
    }
    source
        .get("enum")
        .map(|list| plain(list, source.get("enumNames")))
        .unwrap_or_default()
}

/// Fields of a form-mode `requestedSchema`, in schema order; `None` when a
/// property has a type this app cannot represent faithfully.
fn form_fields(
    schema: &Value,
    allow_custom: bool,
    hoisted: Option<&Value>,
) -> Option<Vec<FormField>> {
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return Some(Vec::new());
    };
    props
        .iter()
        .map(|(key, prop)| {
            let kind = match str_at(prop, "type")? {
                "string" => FieldKind::String,
                "number" => FieldKind::Number,
                "integer" => FieldKind::Integer,
                "boolean" => FieldKind::Boolean,
                "array" => FieldKind::Array,
                _ => return None,
            };
            let options = field_options(prop, hoisted.and_then(|h| h.get(key)));
            Some(FormField {
                key: key.clone(),
                label: str_at(prop, "title")
                    .filter(|t| !t.is_empty())
                    .unwrap_or(key)
                    .to_string(),
                description: str_at(prop, "description")
                    .filter(|d| !d.trim().is_empty())
                    .map(str::to_owned),
                kind,
                required: required.contains(&key.as_str()),
                allow_custom: allow_custom && !options.is_empty(),
                options,
                default: prop.get("default").cloned(),
            })
        })
        .collect()
}

fn parse_request(
    agent_id: &str,
    rpc_id: Value,
    method: &str,
    params: &Value,
) -> Option<PendingRequest> {
    let session_id = str_at(params, "sessionId").map(str::to_owned);
    let meta = params.pointer("/_meta/querymt");
    let meta_str = |k: &str| meta.and_then(|m| str_at(m, k)).filter(|s| !s.is_empty());
    let (kind, title, detail, identity, fallback_key) = if method == "session/request_permission" {
        let tool = params.get("toolCall").unwrap_or(&Value::Null);
        let title = str_at(tool, "title")
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or("Permission request")
            .to_string();
        let tool_kind = str_at(tool, "kind").unwrap_or_default().to_string();
        let accept = crate::session::accept::AcceptAsk::of(tool, meta).map(Box::new);
        let (title, detail) = if accept.is_some() {
            (
                "Accept result".to_owned(),
                "Merging a delegate's result into the session's branch needs approval before \
                 the agent can continue."
                    .to_owned(),
            )
        } else if tool_kind.is_empty() {
            let detail = format!("{title} needs approval before the agent can continue.");
            (title, detail)
        } else {
            let detail =
                format!("{title} ({tool_kind}) needs approval before the agent can continue.");
            (title, detail)
        };
        let options = params
            .get("options")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|o| PermOption {
                id: str_at(o, "optionId").unwrap_or_default().to_string(),
                name: str_at(o, "name").unwrap_or_default().to_string(),
                kind: str_at(o, "kind").unwrap_or_default().to_string(),
            })
            .collect();
        // Reuse the transcript's tool parsing for the command / path preview.
        let summary = crate::session::SessionView::tool_call_summary(tool);
        let fallback = str_at(tool, "toolCallId")
            .filter(|id| !id.is_empty())
            .map(|tc| format!("tc:{}:{tc}", session_id.as_deref().unwrap_or_default()));
        (
            RequestKind::Permission {
                summary,
                options,
                accept,
            },
            title,
            detail,
            meta_str("interaction_id").map(str::to_owned),
            fallback,
        )
    } else if method.trim_start_matches('_') == "elicitation/create" {
        let message = str_at(params, "message").unwrap_or_default().to_string();
        let url = (str_at(params, "mode") == Some("url"))
            .then(|| str_at(params, "url").map(str::to_owned))
            .flatten();
        let schema = params.get("requestedSchema");
        let allow_custom = meta_str("source") == Some("builtin:question")
            || [meta, schema.and_then(|s| s.pointer("/_meta/querymt"))]
                .into_iter()
                .flatten()
                .any(|m| {
                    m.get("allow_custom").and_then(Value::as_bool) == Some(true)
                        || m.get("allowCustom").and_then(Value::as_bool) == Some(true)
                });
        let hoisted = meta.and_then(|m| m.get("optionDescriptions"));
        let (fields, unsupported) = match (url.is_some(), schema) {
            (false, Some(schema)) => match form_fields(schema, allow_custom, hoisted) {
                Some(fields) => (fields, false),
                None => (Vec::new(), true),
            },
            _ => (Vec::new(), false),
        };
        let title = schema
            .and_then(|s| str_at(s, "title"))
            .filter(|t| !t.is_empty())
            .unwrap_or("Elicitation request")
            .to_string();
        let detail = if unsupported {
            format!(
                "{message}\n\nThis form uses field types this app cannot display, so it cannot be submitted here."
            )
        } else {
            message
        };
        (
            RequestKind::Elicitation {
                fields,
                url,
                unsupported,
            },
            title,
            detail,
            meta_str("elicitation_id")
                .or_else(|| str_at(params, "elicitationId"))
                .map(str::to_owned),
            None,
        )
    } else {
        return None;
    };
    let stable = identity.is_some() || fallback_key.is_some();
    let key = match identity.as_ref().or(fallback_key.as_ref()) {
        Some(id) => format!("{agent_id}:{id}"),
        None => format!("{agent_id}:rpc:{rpc_id}"),
    };
    let drafts = match &kind {
        RequestKind::Elicitation { fields, .. } => fields
            .iter()
            .map(|f| FieldDraft {
                value: f.initial_value(),
                custom: None,
            })
            .collect(),
        RequestKind::Permission { .. } => Vec::new(),
    };
    Some(PendingRequest {
        drafts,
        key,
        agent_id: agent_id.to_string(),
        rpc_id: Some(rpc_id),
        session_id,
        identity,
        stable,
        received_ms: now_ms(),
        title,
        detail,
        kind,
        status: RequestStatus::Pending,
        offline: false,
        error: None,
        awaiting_ack: false,
        rejected: false,
    })
}

/// The `content` of an accepted elicitation, or the message to show (desktop
/// `validateElicitationFields` + `buildElicitationResponse`).
pub fn elicitation_content(fields: &[FormField], drafts: &[FieldDraft]) -> Result<Value, String> {
    let mut content = serde_json::Map::new();
    for (field, draft) in fields.iter().zip(drafts) {
        let key = field.key.clone();
        if let Some(custom) = &draft.custom {
            let custom = custom.trim();
            if custom.is_empty() {
                return Err("Please enter a custom response.".into());
            }
            let value = if field.kind == FieldKind::Array {
                json!([custom])
            } else {
                Value::from(custom)
            };
            content.insert(key, value);
            continue;
        }
        let incomplete = || format!("Please complete {}.", field.label);
        let text = match &draft.value {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        match field.kind {
            FieldKind::Boolean => {
                content.insert(key, Value::Bool(draft.value.as_bool().unwrap_or(false)));
            }
            FieldKind::Array => {
                let items = draft.value.as_array().cloned().unwrap_or_default();
                if field.required && items.is_empty() {
                    return Err(incomplete());
                }
                content.insert(key, Value::Array(items));
            }
            FieldKind::Number | FieldKind::Integer => {
                let text = text.trim();
                if text.is_empty() {
                    if field.required {
                        return Err(incomplete());
                    }
                    continue;
                }
                let value = if field.kind == FieldKind::Integer {
                    text.parse::<i64>()
                        .map(Value::from)
                        .map_err(|_| format!("{} must be a whole number.", field.label))?
                } else {
                    text.parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite())
                        .map(Value::from)
                        .ok_or_else(|| format!("{} must be a number.", field.label))?
                };
                content.insert(key, value);
            }
            FieldKind::String => {
                if text.trim().is_empty() {
                    if field.required {
                        return Err(incomplete());
                    }
                    // An empty choice would not match the listed options.
                    if !field.options.is_empty() {
                        continue;
                    }
                }
                content.insert(key, Value::from(text));
            }
        }
    }
    Ok(Value::Object(content))
}

/// Card text of an answered permission (desktop `describePermissionResolution`).
fn permission_resolution(option: &PermOption) -> String {
    match option.kind.as_str() {
        "allow_once" => "Allowed once".into(),
        "allow_always" => "Allowed always".into(),
        "reject_once" => "Rejected once".into(),
        "reject_always" => "Rejected always".into(),
        _ => option.name.clone(),
    }
}

/// Resume authorities for question recovery go only over an encrypted or
/// loopback transport (desktop `supportsElicitationRecoveryTransport`).
fn recovery_transport_ok(endpoint: &Endpoint) -> bool {
    match endpoint {
        Endpoint::Process { .. } => true,
        Endpoint::WebSocket { secure: true, .. } => true,
        Endpoint::WebSocket { address, .. } => {
            let host = address
                .rsplit_once(':')
                .map_or(address.as_str(), |(h, _)| h)
                .trim_matches(['[', ']'])
                .to_ascii_lowercase();
            matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1")
                || host.ends_with(".localhost")
        }
    }
}

const ELICITATION_RECOVERY_VERSION: u64 = 1;
const ELICITATION_RECOVERY_DENIED: i64 = -32003;

/// `querymt/capabilities` advertises the v1 question-recovery contract.
fn supports_elicitation_recovery(caps: &Value) -> bool {
    let has = |list: &str, name: &str| {
        caps.get(list)
            .and_then(Value::as_array)
            .is_some_and(|l| l.iter().any(|m| m.as_str() == Some(name)))
    };
    caps.pointer("/elicitation_recovery/version")
        .and_then(Value::as_u64)
        == Some(ELICITATION_RECOVERY_VERSION)
        && has("methods", "querymt/elicitation/listPendingSessions")
        && has("methods", "querymt/elicitation/attachSession")
        && has("notifications", "querymt/elicitation/recoveryAuthority")
}

/// An OAuth flow waiting for the user to paste the callback code.
#[derive(Clone, Debug)]
pub struct OAuthFlow {
    pub provider: String,
    pub flow_id: String,
    pub needs_code: bool,
}

#[derive(Default)]
pub struct AgentRuntime {
    pub state: ConnState,
    pub agent_title: Option<String>,
    pub agent_version: Option<String>,
    pub capabilities: Option<Value>,
    /// Managed git worktrees, when `initialize` advertises them.
    pub worktrees: Option<launch::WorktreeSupport>,
    /// Profiles of mesh peers, loaded when one is chosen as launch target.
    pub peer_profiles: launch::PeerProfileMap,
    /// Delegate routing per session id.
    pub delegates: HashMap<String, delegates::DelegateState>,
    pub models: Vec<Model>,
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
    delegate_references: DelegateReferences,
    title_order: titles::TitleOrder,
    pub(crate) schedules: automations::ScheduleCatalog,
    pub mesh: Option<MeshStatus>,
    pub mesh_nodes: Vec<MeshNode>,
    pub mesh_invites: Vec<MeshInvite>,
    /// Peers with a saved sharing policy, online or not (`managed_peer_ids`).
    pub managed_peers: Vec<String>,
    /// Peer id -> what this machine and the peer share with each other.
    pub sharing: mesh_access::SharingMap,
    remote_usage_wake: Option<(f64, Task<()>)>,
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
    invite_request: u64,
    /// Model providers of `_querymt/auth/status`.
    pub providers: Vec<ProviderAuth>,
    /// MCP server logins (`mcp:<server>`) of `_querymt/auth/status`: they
    /// share the auth methods but are not model providers.
    pub mcp_servers: Vec<ProviderAuth>,
    /// `_querymt/auth/status` answered since connecting.
    pub providers_loaded: bool,
    /// Why the last `_querymt/auth/status` failed.
    pub providers_error: Option<String>,
    /// Plan, usage limits and credits per provider (`querymt/auth/account`).
    pub accounts: accounts::Accounts,
    /// `_querymt/models` answered (or failed) since connecting.
    pub models_loaded: bool,
    /// Provider -> why the agent could not list its models
    /// (`meta.provider_errors` of `_querymt/models`).
    pub model_errors: std::collections::BTreeMap<String, String>,
    /// A `querymt/models/changed` arrived while models were being read.
    models_reload_queued: bool,
    /// The last models read started, and the one whose answer is shown:
    /// a read never replaces the answer of a later one.
    models_read_started: u64,
    models_read_applied: u64,
    /// Recipe downloads, the pick that waits for one, and notices (`store::recipes`).
    pub recipes: recipes::RecipeState,
    pub profiles: Vec<Profile>,
    /// The profile the agent starts sessions on when none is asked for
    /// (`active_profile_id` of `_querymt/profiles`).
    pub active_profile: Option<String>,
    pub oauth: Option<OAuthFlow>,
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
    pub log: agent_log::AgentLog,
    /// JSON-RPC traffic across reconnects (debug events, Developer mode).
    pub wire: Rc<crate::rpc_log::WireLog>,
    pub pid: Option<u32>,
    /// Whether the local agent process was started allowed to report to
    /// QueryMT; a change of the choice reaches it on its next start.
    pub started_telemetry: bool,
    /// Set when the local agent process has exited; what an install waits on.
    exit: Option<transport::Exit>,
    pub connected_at: Option<f64>,
    pub busy: bool,
    pub(crate) rpc: Option<Rc<RpcClient>>,
    tasks: Vec<Task<()>>,
    generation: u64,
    /// Consecutive automatic reconnect attempts since the last success.
    reconnect_attempt: u32,
    refresh_scheduled: bool,
    /// The connection generation a pinned-list refresh after `pinsChanged`
    /// is pending for. A newer generation dropped that task, so a pending
    /// mark of an older one blocks nothing.
    pins_refresh_scheduled: Option<u64>,
    /// The connection generation a mesh re-read after `mesh/joined`,
    /// `mesh/left` or `peerExpired` is pending for (see above).
    mesh_refresh_scheduled: Option<u64>,
    /// Session id -> MCP servers it had to leave out (sign-in notice).
    skipped_mcp: HashMap<String, Vec<mcp_notice::SkippedMcp>>,
    /// Session id -> resume authority for re-attaching its pending questions
    /// after a reconnect (`querymt/elicitation/recoveryAuthority`).
    resume_authorities: HashMap<String, String>,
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
        self.mesh_nodes
            .iter()
            .find(|n| n.id == id && !n.label.trim().is_empty())
            .map(|n| n.label.clone())
            .or_else(|| self.peer_labels.get(id).cloned())
            .unwrap_or_else(|| crate::util::short_peer(id))
    }

    /// Keep the names the mesh list gives its nodes, for when they go
    /// offline. A blank label is no name.
    fn remember_peer_labels(&mut self) {
        for n in self
            .mesh_nodes
            .iter()
            .filter(|n| !n.label.trim().is_empty())
        {
            self.peer_labels.insert(n.id.clone(), n.label.clone());
        }
    }

    /// Models served by a mesh node without a `node_label` take the node's
    /// name from the mesh list.
    fn name_model_nodes(&mut self) {
        let names: Vec<Option<String>> = self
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
        for (m, name) in self.models.iter_mut().zip(names) {
            if let Some(name) = name {
                m.node = Some(name);
            }
        }
    }

    fn set_models(&mut self, models: Vec<Model>) {
        self.models = models;
        self.name_model_nodes();
    }

    /// Takes a models answer: the list and the providers that failed to
    /// list theirs. A provider failure is logged when it is new or changed.
    fn apply_models(&mut self, models: ModelsAnswer) {
        for (provider, error) in &models.errors {
            if self.model_errors.get(provider) != Some(error) {
                self.log_warn(format!("Could not list {provider} models: {error}"));
            }
        }
        self.model_errors = models.errors;
        self.set_models(models.models);
    }

    /// Starts a models read. It is pending (a `models/changed` meanwhile is
    /// queued) until [`Self::end_models_read`], after its `modelInfo`.
    fn begin_models_read(&mut self) -> u64 {
        self.models_read_started += 1;
        self.pending.insert("models".into());
        self.models_reload_queued = false;
        self.models_read_started
    }

    /// Takes the answer of `read` unless a later read's is already shown
    /// (its list and its provider errors).
    fn apply_models_read(&mut self, read: u64, models: ModelsAnswer) {
        if read < self.models_read_applied {
            return;
        }
        self.models_read_applied = read;
        self.apply_models(models);
    }

    /// `read` is done; models stay pending while a later read runs.
    fn end_models_read(&mut self, read: u64) {
        if read == self.models_read_started {
            self.pending.remove("models");
        }
    }

    /// Every loaded copy of a session: the catalog row and nested child rows.
    fn sessions_mut<'a>(
        &'a mut self,
        session_id: &'a str,
    ) -> impl Iterator<Item = &'a mut SessionSummary> + 'a {
        self.sessions
            .iter_mut()
            .chain(
                self.children
                    .values_mut()
                    .flat_map(|c| c.sessions.iter_mut()),
            )
            .filter(move |s| s.id == session_id)
    }

    fn begin_session_action(&mut self, session_id: &str) {
        self.session_pending.insert(session_id.to_string());
        self.session_errors.remove(session_id);
    }

    fn end_session_action(&mut self, session_id: &str, error: Option<String>) {
        self.session_pending.remove(session_id);
        if let Some(error) = error {
            self.log_error(error.clone());
            self.session_errors.insert(session_id.to_string(), error);
        }
    }

    /// Note something about this agent in its log.
    fn log(&mut self, line: impl Into<String>) {
        self.log_at(agent_log::Level::Info, line.into());
    }

    /// A request or capability that did not work; the agent still runs.
    fn log_warn(&mut self, line: impl Into<String>) {
        self.log_at(agent_log::Level::Warn, line.into());
    }

    fn log_error(&mut self, line: impl Into<String>) {
        self.log_at(agent_log::Level::Error, line.into());
    }

    fn log_at(&mut self, level: agent_log::Level, line: String) {
        #[cfg(not(target_family = "wasm"))]
        if std::env::var_os("QMT_DEBUG").is_some() {
            eprintln!("[agent] {line}");
        }
        self.log.push_app(level, line);
    }

    /// One stderr line of the agent process.
    fn log_agent(&mut self, line: &str) {
        #[cfg(not(target_family = "wasm"))]
        if std::env::var_os("QMT_DEBUG").is_some() {
            eprintln!("[agent stderr] {line}");
        }
        self.log.push_agent(line);
    }

    pub fn is_connected(&self) -> bool {
        self.state == ConnState::Connected
    }

    /// `querymt_control_version` reported by `_querymt/capabilities`.
    pub fn control_version(&self) -> Option<u64> {
        self.capabilities
            .as_ref()?
            .get("querymt_control_version")?
            .as_u64()
    }

    /// Enabled flags of a capabilities object, e.g. `transport` or `features`.
    pub fn capability_flags(&self, group: &str) -> Vec<String> {
        let Some(Value::Object(map)) = self.capabilities.as_ref().and_then(|c| c.get(group)) else {
            return vec![];
        };
        map.iter()
            .filter(|(_, v)| v.as_bool() == Some(true))
            .map(|(k, _)| k.replace('_', " "))
            .collect()
    }

    /// Whether `_querymt/capabilities` lists a logical method (`querymt/session/steer`).
    pub fn supports_method(&self, method: &str) -> bool {
        self.capabilities
            .as_ref()
            .and_then(|c| c.get("methods"))
            .and_then(Value::as_array)
            .is_some_and(|m| m.iter().any(|v| v.as_str() == Some(method)))
    }

    pub fn feature(&self, name: &str) -> bool {
        self.capabilities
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
        self.capabilities
            .as_ref()
            .and_then(|c| c.get("methods"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
    }
}

// ---------------------------------------------------------------------------
// Persistence

/// A string preference that reads a value of any other type as unset, so one
/// bad key never loses the whole saved state.
fn lenient_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) => s,
        _ => String::new(),
    })
}

/// An optional string preference: anything but a non-blank string reads as
/// unset (the theme's or the app's value).
fn lenient_opt_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s),
        _ => None,
    })
}

/// An optional size preference: anything but a finite number reads as unset.
fn lenient_opt_size<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<f32>, D::Error> {
    Ok(serde_json::Value::deserialize(d)?
        .as_f64()
        .map(|v| v as f32)
        .filter(|v| v.is_finite()))
}

/// The version of the appearance preferences (theme keys, accent meaning).
///
/// Version 0 is a file saved before themes existed, which stored `orange`
/// as the accent when it was merely the default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct AppearanceVersion(u32);

impl AppearanceVersion {
    pub const CURRENT: Self = Self(1);

    /// What a file without the key was saved by.
    pub fn legacy() -> Self {
        Self(0)
    }

    /// A present value that is not a version is read as current, so garbage
    /// never triggers the migration.
    fn lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(serde_json::Value::deserialize(d)?
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .map_or(Self::CURRENT, Self))
    }
}

impl Default for AppearanceVersion {
    fn default() -> Self {
        Self::CURRENT
    }
}

/// How a diff shows the two sides of a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffLayout {
    /// Removed lines before added lines, in one column.
    #[default]
    Unified,
    /// Old and new side by side.
    Split,
}

impl DiffLayout {
    pub fn toggled(self) -> Self {
        match self {
            Self::Unified => Self::Split,
            Self::Split => Self::Unified,
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Prefs {
    pub dark: Option<bool>,
    #[serde(default)]
    pub cwd: String,
    /// Agent id -> model id used for new sessions.
    #[serde(default)]
    pub launch_models: HashMap<String, String>,
    pub primary_agent: Option<String>,
    /// Update channel, automatic checks and the skipped version.
    #[serde(default)]
    pub updates: crate::update::UpdatePrefs,
    /// Usage data: whether update checks, local agents and this app may
    /// report to QueryMT (see `usage_data`). `None`: not asked yet, which
    /// behaves as off until the setup page (or skipping setup) decides.
    #[serde(default)]
    pub telemetry: Option<bool>,
    /// Seeded agents the user deleted (only `local-qmtcode`); they are not
    /// added again on later starts. Reset app data clears the list.
    #[serde(default)]
    pub dismissed_seeds: Vec<String>,
    #[serde(default)]
    pub sidebar_collapsed: bool,
    /// Width of the turn diff panel the user dragged it to; `None` keeps the
    /// default (44% of the page, at most the chat width).
    #[serde(default)]
    pub turn_diff_width: Option<f32>,
    /// Layout of every diff (turn changes panel and edit cards); `None`:
    /// unified.
    #[serde(default)]
    pub diff_layout: Option<DiffLayout>,
    /// Accent preset id (`blue`, `orange`, …); empty: the theme's own accent.
    #[serde(default)]
    pub accent: String,
    /// Theme key of the dark appearance; empty, unknown or a light theme's
    /// key: QueryMT Dark. Kept as saved until the user picks another.
    #[serde(default, deserialize_with = "lenient_string")]
    pub theme_dark: String,
    /// Theme key of the light appearance (as `theme_dark`).
    #[serde(default, deserialize_with = "lenient_string")]
    pub theme_light: String,
    /// Interface font family; `None`: the theme's, else IBM Plex Sans.
    #[serde(default, deserialize_with = "lenient_opt_string")]
    pub ui_font_family: Option<String>,
    /// Interface size in px (the window's rem size); `None`: the theme's,
    /// else 16.
    #[serde(default, deserialize_with = "lenient_opt_size")]
    pub ui_font_size: Option<f32>,
    /// Code font family; `None`: the theme's, else IBM Plex Mono.
    #[serde(default, deserialize_with = "lenient_opt_string")]
    pub mono_font_family: Option<String>,
    /// Code size in px; `None`: the theme's, else 13.
    #[serde(default, deserialize_with = "lenient_opt_size")]
    pub mono_font_size: Option<f32>,
    /// Which version of the appearance preferences saved this file.
    #[serde(
        default = "AppearanceVersion::legacy",
        deserialize_with = "AppearanceVersion::lenient"
    )]
    pub appearance_version: AppearanceVersion,
    #[serde(default)]
    pub show_pinned_sidebar: bool,
    /// Tab order of the sidebar's open sessions (`agent/session`, top first).
    #[serde(default)]
    pub sidebar_open_order: Vec<String>,
    /// Tab order of the sidebar's pinned sessions.
    #[serde(default)]
    pub sidebar_pinned_order: Vec<String>,
    /// Launch mode for new sessions (`build`, `plan`, `review`).
    #[serde(default)]
    pub launch_mode: String,
    /// Reasoning effort for new sessions (`auto`, `low`, …).
    #[serde(default)]
    pub launch_reasoning: String,
    /// Agent id -> profile id for new sessions; absent means the agent default.
    #[serde(default)]
    pub launch_profiles: HashMap<String, String>,
    /// Agent id -> most recently used model keys across all modes (newest first).
    #[serde(default)]
    pub recent_models: HashMap<String, Vec<String>>,
    /// Agent id -> mode id -> selection key of the model last picked in that
    /// mode.
    #[serde(default)]
    pub mode_picks: HashMap<String, HashMap<String, String>>,
    /// Recently opened root sessions as (agent id, session id), newest first.
    #[serde(default)]
    pub recent_sessions: Vec<(String, String)>,
    /// Mouse-wheel smoothing preset (`off`, `snappy`, `normal`, `smooth`, `glide`).
    #[serde(default)]
    pub scroll_smoothing: String,
    /// Mouse-wheel motion curve (`ease_out`, `ease_in_out`).
    #[serde(default)]
    pub scroll_curve: String,
    /// Mouse-wheel inertia (`off`, `light`, `strong`).
    #[serde(default)]
    pub scroll_inertia: String,
    /// Fade streamed reply text in word by word; `None` means on.
    #[serde(default)]
    pub stream_fade: Option<bool>,
    /// How image attachments are sent in prompts.
    #[serde(default)]
    pub image_send_mode: ImageSendMode,
    /// Shortcut that sends a prompt from the composers.
    #[serde(default)]
    pub send_shortcut: SendShortcut,
    /// List sessions owned by mesh peers alongside local ones.
    #[serde(default)]
    pub show_remote_sessions: bool,
    /// Mesh peers (node ids) whose sessions are listed when
    /// `show_remote_sessions` is on.
    #[serde(default)]
    pub remote_session_peers: Vec<String>,
    /// Time zone last picked for an automation; empty: the system zone.
    #[serde(default)]
    pub schedule_timezone: String,
    /// First-run setup finished or skipped.
    #[serde(default)]
    pub onboarding: setup::Onboarding,
    /// Workspace folders saved on the Workspaces page, newest first: paths
    /// on the machine where the agent runs.
    #[serde(default)]
    pub workspaces: Vec<String>,
    /// Recent model keys per (agent, profile, delegate).
    #[serde(default)]
    pub recent_delegate_models: HashMap<String, Vec<String>>,
    /// Developer-only tools: protocol debug events, message metadata.
    #[serde(default)]
    pub developer_mode: bool,
    /// The quick panel (desktop only).
    #[serde(default)]
    pub quick: QuickPrefs,
}

/// Settings of the quick panel. Off until the end-to-end checks on every
/// platform pass (change `quick-panel-default` then).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickPrefs {
    /// The panel, its shortcut, the tray icon and the background mode are on.
    #[serde(default)]
    pub enabled: bool,
    /// Global shortcut in `global-hotkey` form (`alt+Space`); empty: the
    /// platform default.
    #[serde(default)]
    pub shortcut: String,
    /// How the session picker lays its sessions out.
    #[serde(default)]
    pub picker_layout: PickerLayout,
    /// Where the user left the panel, per display (its uuid, else its id).
    #[serde(default)]
    pub positions: std::collections::BTreeMap<String, QuickPosition>,
}

/// Where the user left the quick panel on one display: its edges in logical
/// pixels from the display's top-left corner. Which edge is kept on reopening
/// is the one the platform keeps while the panel grows (design D18).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickPosition {
    pub left: i32,
    pub top: i32,
    pub bottom: i32,
}

/// The quick panel's session picker: one line per session, or cards in two
/// columns with each session's progress.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PickerLayout {
    #[default]
    List,
    Grid,
}

impl PickerLayout {
    #[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
    pub fn other(self) -> Self {
        match self {
            Self::List => Self::Grid,
            Self::Grid => Self::List,
        }
    }
}

impl Prefs {
    /// The theme shown in the dark or light appearance: the saved key, or the
    /// QueryMT theme when it is empty, unknown or of the other appearance.
    pub fn theme_id(&self, dark: bool) -> crate::theme::ThemeId {
        let saved = if dark {
            &self.theme_dark
        } else {
            &self.theme_light
        };
        crate::theme::ThemeId::resolve(saved, dark)
    }

    /// The saved accent: a preset, or the shown theme's own.
    pub fn accent_choice(&self) -> crate::theme::Accent {
        crate::theme::Accent::parse(&self.accent)
    }

    /// The user's font choices, for [`crate::theme::apply_with`].
    pub fn fonts(&self) -> crate::theme::FontPrefs {
        crate::theme::FontPrefs {
            ui_family: self.ui_font_family.clone(),
            ui_size: self.ui_font_size,
            mono_family: self.mono_font_family.clone(),
            mono_size: self.mono_font_size,
        }
    }

    /// What to show in the `dark` or light appearance.
    pub fn appearance(&self, dark: bool) -> crate::theme::Appearance {
        crate::theme::Appearance {
            theme: self.theme_id(dark),
            accent: self.accent_choice(),
        }
    }
    /// Peers whose sessions the catalog asks for (desktop `remoteNodeIds`).
    pub fn remote_node_ids(&self) -> Vec<String> {
        if self.show_remote_sessions {
            self.remote_session_peers.clone()
        } else {
            Vec::new()
        }
    }

    /// Whether a session of `node` (None: local) belongs in the catalog.
    pub fn shows_node(&self, node: Option<&str>) -> bool {
        node.is_none_or(|n| {
            self.show_remote_sessions && self.remote_session_peers.iter().any(|p| p == n)
        })
    }
}

/// Key combination that sends a prompt; the others insert a new line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendShortcut {
    #[default]
    Enter,
    ShiftEnter,
    /// Ctrl+Enter, or Cmd+Enter on macOS.
    SecondaryEnter,
}

impl SendShortcut {
    /// Whether an Enter press with these modifiers sends the prompt.
    pub fn submits(self, shift: bool, secondary: bool) -> bool {
        match self {
            Self::Enter => !shift,
            Self::ShiftEnter => shift,
            Self::SecondaryEnter => secondary,
        }
    }
}

/// ACP encoding of image attachments in a prompt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageSendMode {
    /// Native ACP `image` content blocks.
    #[default]
    Image,
    /// Embedded `resource` blocks, for agents without image prompt support.
    Resource,
}

impl Prefs {
    pub fn mode(&self) -> &str {
        if self.launch_mode.is_empty() {
            "build"
        } else {
            &self.launch_mode
        }
    }

    pub fn reasoning(&self) -> &str {
        if self.launch_reasoning.is_empty() {
            "auto"
        } else {
            &self.launch_reasoning
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Persisted {
    configs: Vec<AgentConfig>,
    #[serde(default)]
    prefs: Prefs,
    /// Saved MCP servers: names, transport, command, URL host and the names of
    /// variables and headers. Never a secret value (see `mcp_secrets`).
    #[serde(default)]
    mcp_servers: Vec<mcp_servers::SavedMcpServer>,
    /// agent id → session id → ids of the saved servers attached to it.
    #[serde(default)]
    session_mcp: HashMap<String, HashMap<String, Vec<String>>>,
}

#[cfg(not(target_family = "wasm"))]
fn state_path() -> Option<std::path::PathBuf> {
    Some(dirs::config_dir()?.join("querymt-gpui").join("state.json"))
}

fn load_persisted() -> Option<Persisted> {
    #[cfg(not(target_family = "wasm"))]
    let text = std::fs::read_to_string(state_path()?).ok()?;
    #[cfg(target_family = "wasm")]
    let text = web_sys::window()?
        .local_storage()
        .ok()??
        .get_item("querymt-gpui:state")
        .ok()??;
    serde_json::from_str(&text).ok()
}

/// The quick panel settings as saved, read before the app starts (a second
/// instance decides from them whether to forward its request).
#[cfg(not(target_family = "wasm"))]
pub fn persisted_quick_prefs() -> QuickPrefs {
    load_persisted().map(|p| p.prefs.quick).unwrap_or_default()
}

/// The usage data choice as saved, after the upgrade rule, read before the
/// app starts (the exporter is built before the store exists).
#[cfg(not(target_family = "wasm"))]
pub fn persisted_telemetry() -> Option<bool> {
    let loaded = load_persisted();
    let existed = loaded.is_some();
    crate::usage_data::after_load(existed, loaded.and_then(|p| p.prefs.telemetry))
}

fn save_persisted(state: &Persisted) {
    // Tests must never overwrite the user's state.
    if cfg!(test) {
        return;
    }
    let Ok(text) = serde_json::to_string_pretty(state) else {
        return;
    };
    #[cfg(not(target_family = "wasm"))]
    if let Some(path) = state_path() {
        // Write a sibling file and rename it over the old one, so a crash or a
        // full disk mid-write never leaves a truncated state file behind.
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, text)?;
            std::fs::rename(&tmp, &path)
        };
        if let Err(err) = write() {
            eprintln!("querymt-gpui: failed to save {}: {err}", path.display());
        }
    }
    #[cfg(target_family = "wasm")]
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        // Quota or private-mode failures are not actionable here; the next
        // successful save rewrites the whole state.
        let _ = storage.set_item("querymt-gpui:state", &text);
    }
}

/// Agents to add on first run (or that the environment asks for).
fn seed_configs(cx: &App) -> Vec<AgentConfig> {
    let mut seeds = Vec::new();
    #[cfg(not(target_family = "wasm"))]
    {
        let from_arg = cx
            .try_global::<crate::CliArgs>()
            .and_then(|args| args.agent.clone());
        if let Some(address) = from_arg.or_else(|| std::env::var("QMT_AGENT").ok())
            && let Ok((address, secure)) = normalize_address(&address)
        {
            seeds.push(AgentConfig {
                id: format!("ws-{address}"),
                name: address.clone(),
                endpoint: Endpoint::WebSocket { address, secure },
                auto_start: true,
                host_managed: false,
            });
        }
        let exe = std::env::current_exe().ok();
        let path_var = std::env::var_os("PATH");
        seeds.extend(local_qmtcode_seed(
            exe.as_deref(),
            path_var.as_deref(),
            std::env::consts::EXE_SUFFIX,
        ));
    }
    #[cfg(target_family = "wasm")]
    let _ = cx;
    #[cfg(target_family = "wasm")]
    if let Some(location) = web_sys::window().map(|w| w.location()) {
        // `?agent=host:port` points the page at a specific server; otherwise
        // the server serving this page is the agent (embedded mode).
        let query = location.search().unwrap_or_default();
        let requested = query
            .trim_start_matches('?')
            .split('&')
            .find_map(|kv| kv.strip_prefix("agent="))
            .map(|v| {
                js_sys::decode_uri_component(v)
                    .ok()
                    .and_then(|s| s.as_string())
                    .unwrap_or(v.into())
            });
        let protocol = location.protocol().unwrap_or_default();
        let (address, secure, host_managed) = match requested {
            Some(addr) => match normalize_address(&addr) {
                Ok((a, s)) => (Some(a), s, false),
                Err(_) => (None, false, false),
            },
            None if protocol == "http:" || protocol == "https:" => {
                (location.host().ok(), protocol == "https:", true)
            }
            None => (None, false, false),
        };
        if let Some(address) = address {
            seeds.push(AgentConfig {
                id: format!("ws-{address}"),
                name: if host_managed {
                    "This server".into()
                } else {
                    address.clone()
                },
                endpoint: Endpoint::WebSocket { address, secure },
                auto_start: true,
                host_managed,
            });
        }
    }
    seeds
}

/// Id of the seeded agent that runs the bundled (or PATH) qmtcode.
#[cfg(not(target_family = "wasm"))]
const LOCAL_QMTCODE_ID: &str = "local-qmtcode";

/// "Local qmtcode", when a bundled copy exists or qmtcode is on PATH.
#[cfg(not(target_family = "wasm"))]
fn local_qmtcode_seed(
    exe: Option<&std::path::Path>,
    path_var: Option<&std::ffi::OsStr>,
    exe_suffix: &str,
) -> Option<AgentConfig> {
    crate::local_agent::available_with_suffix(exe, path_var, exe_suffix).then(|| AgentConfig {
        id: LOCAL_QMTCODE_ID.into(),
        name: "Local qmtcode".into(),
        endpoint: Endpoint::Process {
            command: "qmtcode --acp".into(),
        },
        auto_start: true,
        host_managed: false,
    })
}

/// Whether two endpoints mean the same agent. A local command line is
/// compared without the mesh argument the app adds itself
/// ([`mesh_toggle`]), so turning mesh on never seeds a second local agent.
fn same_endpoint(a: &Endpoint, b: &Endpoint) -> bool {
    #[cfg(not(target_family = "wasm"))]
    if let (Endpoint::Process { command: a }, Endpoint::Process { command: b }) = (a, b) {
        return crate::local_agent::with_mesh(a, false) == crate::local_agent::with_mesh(b, false);
    }
    a == b
}

/// The agents, preferences and first-run flag a start begins with: the saved
/// state (if any) plus the seeds that are neither already present nor
/// dismissed.
fn startup_state(
    loaded: Option<Persisted>,
    seeds: Vec<AgentConfig>,
) -> (Vec<AgentConfig>, Prefs, bool) {
    // No saved state: a fresh install, decided before anything is saved.
    // State saved before setup existed is an existing user: setup is done.
    let first_run = loaded.is_none();
    let mut persisted = loaded.unwrap_or_default();
    if !first_run && !persisted.prefs.onboarding.done() {
        persisted.prefs.onboarding = setup::Onboarding {
            version: setup::ONBOARDING_VERSION,
            completed_at: Some(crate::util::rfc3339_now()),
            skipped_at: None,
        };
    }
    // A state saved before the usage data choice existed is an existing user:
    // on, as the default says. A fresh install stays undecided.
    persisted.prefs.telemetry =
        crate::usage_data::after_load(!first_run, persisted.prefs.telemetry);
    // Before themes existed `orange` was what the Accent row saved while it
    // showed the default selected, not a choice: it is the theme's accent now.
    if persisted.prefs.appearance_version < AppearanceVersion::CURRENT {
        if persisted.prefs.accent == "orange" {
            persisted.prefs.accent.clear();
        }
        persisted.prefs.appearance_version = AppearanceVersion::CURRENT;
    }
    let mut configs = persisted.configs;
    for seed in seeds {
        if persisted.prefs.dismissed_seeds.contains(&seed.id) {
            continue;
        }
        if !configs
            .iter()
            .any(|c| c.id == seed.id || same_endpoint(&c.endpoint, &seed.endpoint))
        {
            configs.insert(0, seed);
        }
    }
    (configs, persisted.prefs, first_run)
}

// ---------------------------------------------------------------------------
// Store

/// The start page's choice of where the next session runs. A launch copies it
/// into its [`launch::LaunchRequest`]; its progress belongs to the caller.
#[derive(Default)]
pub struct LaunchState {
    /// Mesh peer the next session runs on; `None`: the agent's machine.
    pub target: Option<String>,
    /// Worktree placement of the next local session.
    pub worktree: launch::WorktreeMode,
    /// Profile on the target peer; `None`: the peer's active profile.
    pub remote_profile: Option<String>,
    /// MCP servers (ids of saved servers and connectors) checked for the next
    /// session, in the order they were checked; one list for every agent,
    /// read per agent through [`AgentsStore::launch_mcp`]. A launch uses up
    /// the ids it sends.
    pub mcp: Vec<String>,
}

/// How many models a recent list keeps.
const RECENT_MODELS: usize = 5;

/// The open sessions. The index is weak: a session lives exactly as long as
/// some surface holds its entity.
#[derive(Default)]
struct OpenSessions {
    hub: HashMap<SessionKey, WeakEntity<OpenSession>>,
    /// What the store hears from each live session.
    subs: HashMap<SessionKey, Subscription>,
    /// A session a test window starts with in its main pane.
    #[cfg(test)]
    test_main: Option<Entity<OpenSession>>,
}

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
    pub fn new(cx: &mut Context<Self>) -> Self {
        let loaded = load_persisted();
        let mcp = loaded.as_ref().map_or_else(Default::default, |p| {
            mcp_servers::McpServers::new(p.mcp_servers.clone(), p.session_mcp.clone())
        });
        let (configs, prefs, first_run) = startup_state(loaded, seed_configs(cx));
        let mut this = Self {
            configs,
            prefs,
            launch: LaunchState::default(),
            mcp,
            mcp_live: Default::default(),
            open_sessions: Default::default(),
            requests: Vec::new(),
            runtime: HashMap::new(),
            sidebar: Default::default(),
            early_commands: Default::default(),
            #[cfg(not(target_family = "wasm"))]
            updates: Default::default(),
            #[cfg(not(target_family = "wasm"))]
            mesh_switch: mesh_toggle::MeshSwitch::new(crate::local_agent::bundled_available()),
            join: None,
            waiting_links: Vec::new(),
            #[cfg(not(target_family = "wasm"))]
            exiting: Vec::new(),
            first_run,
        };
        this.save();
        #[cfg(not(target_family = "wasm"))]
        this.start_update_scheduler(cx);
        let auto: Vec<String> = this
            .configs
            .iter()
            .filter(|c| c.auto_start)
            .map(|c| c.id.clone())
            .collect();
        for id in auto {
            this.connect(&id, cx);
        }
        this
    }

    pub fn save(&self) {
        save_persisted(&self.persisted());
    }

    /// What `state.json` holds.
    fn persisted(&self) -> Persisted {
        Persisted {
            configs: self.configs.clone(),
            prefs: self.prefs.clone(),
            mcp_servers: self.mcp.saved().to_vec(),
            session_mcp: self.mcp.attached_map().clone(),
        }
    }

    // ---- queries ------------------------------------------------------------

    pub fn config(&self, id: &str) -> Option<&AgentConfig> {
        self.configs.iter().find(|c| c.id == id)
    }

    pub fn runtime(&self, id: &str) -> Option<&AgentRuntime> {
        self.runtime.get(id)
    }

    /// Display name of the mesh node serving `m` on `agent`: the catalog's
    /// label, else [`AgentRuntime::peer_name`]. `None` for the agent's own
    /// models.
    pub fn model_node_name(&self, agent: &str, m: &Model) -> Option<String> {
        let id = m.node_id.as_deref()?;
        m.raw
            .get("node_label")
            .and_then(Value::as_str)
            .filter(|label| !label.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| Some(self.runtime(agent)?.peer_name(id)))
            .or_else(|| Some(crate::util::short_peer(id)))
    }

    pub fn state(&self, id: &str) -> ConnState {
        self.runtime
            .get(id)
            .map(|r| r.state.clone())
            .unwrap_or_default()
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

    /// [`Self::primary_agent`], borrowed (no list of connected agents is built).
    pub fn primary_agent_id(&self) -> Option<&str> {
        let mut connected = self.configs.iter().filter(|c| {
            self.runtime
                .get(&c.id)
                .is_some_and(AgentRuntime::is_connected)
        });
        let first = connected.clone().next();
        match self.prefs.primary_agent.as_deref() {
            Some(preferred) if connected.any(|c| c.id == preferred) => Some(preferred),
            _ => first.map(|c| c.id.as_str()),
        }
    }

    /// Sessions of connected agents; remote ones only from included peers.
    pub fn all_sessions(&self) -> Vec<&SessionSummary> {
        self.runtime
            .values()
            .filter(|r| r.is_connected())
            .flat_map(|r| r.sessions.iter())
            .filter(|s| {
                self.prefs
                    .shows_node(s.remote.as_ref().map(|r| r.node_id.as_str()))
            })
            .collect()
    }

    /// Turn listing of mesh peers' sessions on or off, then reload the
    /// catalogs so they include or drop those sessions.
    pub fn set_show_remote_sessions(&mut self, on: bool, cx: &mut Context<Self>) {
        self.prefs.show_remote_sessions = on;
        self.save();
        self.refresh_all(cx);
        cx.notify();
    }

    /// Include or exclude one mesh peer's sessions, then reload the catalogs.
    pub fn set_remote_session_peer(&mut self, node: &str, on: bool, cx: &mut Context<Self>) {
        let peers = &mut self.prefs.remote_session_peers;
        peers.retain(|p| p != node);
        if on {
            peers.push(node.to_string());
        }
        self.save();
        if self.prefs.show_remote_sessions {
            self.refresh_all(cx);
        }
        cx.notify();
    }

    pub fn models(&self, id: &str) -> &[Model] {
        self.runtime.get(id).map_or(&[], |r| &r.models)
    }

    pub fn profiles(&self, id: &str) -> &[Profile] {
        self.runtime.get(id).map_or(&[], |r| &r.profiles)
    }

    /// Profile for new sessions on `agent_id`: the saved choice while the agent
    /// still offers it, otherwise [`DEFAULT_PROFILE`].
    pub fn launch_profile(&self, agent_id: &str) -> &str {
        let profiles = self.profiles(agent_id);
        self.prefs
            .launch_profiles
            .get(agent_id)
            .filter(|id| profiles.iter().any(|p| &p.id == *id))
            .map_or(DEFAULT_PROFILE, String::as_str)
    }

    pub fn set_launch_profile(&mut self, agent_id: &str, profile_id: &str, cx: &mut Context<Self>) {
        if profile_id == DEFAULT_PROFILE {
            self.prefs.launch_profiles.remove(agent_id);
        } else {
            self.prefs
                .launch_profiles
                .insert(agent_id.to_string(), profile_id.to_string());
        }
        self.save();
        cx.notify();
    }

    /// The model a launch starts on: `choice` (a selection key) when the
    /// agent lists it, else the launch default.
    pub fn model_to_launch(
        &self,
        agent_id: &str,
        mode: &str,
        choice: Option<&str>,
    ) -> Option<&Model> {
        choice
            .and_then(|key| find_model(self.models(agent_id), key))
            .or_else(|| self.launch_model(agent_id, mode))
    }

    /// The model last picked in `mode` on the agent, when the agent offers
    /// it (exactly: a model whose machine is gone is absent, never replaced
    /// by the same model on another machine).
    pub fn mode_pick(&self, agent_id: &str, mode: &str) -> Option<&Model> {
        let key = self.prefs.mode_picks.get(agent_id)?.get(mode)?;
        find_model_exact(self.models(agent_id), key)
    }

    /// The model a new session in `mode` starts on: the mode's pick, else the
    /// one last chosen for new sessions, else the agent's first.
    pub fn launch_model(&self, agent_id: &str, mode: &str) -> Option<&Model> {
        let models = self.models(agent_id);
        self.mode_pick(agent_id, mode)
            .or_else(|| {
                self.prefs
                    .launch_models
                    .get(agent_id)
                    .and_then(|key| find_model(models, key))
            })
            .or_else(|| models.first())
    }

    pub fn needs_attention(&self, id: &str) -> Option<String> {
        match &self.runtime.get(id)?.state {
            ConnState::Failed(reason) => Some(reason.clone()),
            _ => None,
        }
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

    pub fn delete_config(&mut self, id: &str, cx: &mut Context<Self>) {
        self.disconnect(id, cx);
        self.runtime.remove(id);
        self.configs.retain(|c| c.id != id);
        self.prefs.launch_models.remove(id);
        self.prefs.mode_picks.remove(id);
        self.prefs.launch_profiles.remove(id);
        // A deleted seeded agent stays deleted; `--agent` agents come back
        // whenever they are requested again.
        #[cfg(not(target_family = "wasm"))]
        if id == LOCAL_QMTCODE_ID && !self.prefs.dismissed_seeds.iter().any(|s| s == id) {
            self.prefs.dismissed_seeds.push(id.to_owned());
        }
        self.save();
        cx.notify();
    }

    pub fn toggle_auto_start(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(config) = self.configs.iter_mut().find(|c| c.id == id) {
            config.auto_start = !config.auto_start;
            self.save();
            cx.notify();
        }
    }

    /// Turn the quick panel on or off.
    #[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
    pub fn set_quick_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.prefs.quick.enabled != on {
            self.prefs.quick.enabled = on;
            self.save();
            cx.notify();
        }
    }

    /// The shortcut of the quick panel (`global-hotkey` form).
    #[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
    pub fn set_quick_shortcut(&mut self, shortcut: &str, cx: &mut Context<Self>) {
        if self.prefs.quick.shortcut != shortcut {
            self.prefs.quick.shortcut = shortcut.to_owned();
            self.save();
            cx.notify();
        }
    }

    /// Remember where the quick panel was left on `display`, in memory: the
    /// panel writes it to disk once the window stops moving.
    #[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
    pub fn remember_quick_position(&mut self, display: String, position: QuickPosition) {
        self.prefs.quick.positions.insert(display, position);
    }

    /// The layout of the quick panel's session picker.
    #[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
    pub fn set_quick_picker_layout(&mut self, layout: PickerLayout, cx: &mut Context<Self>) {
        if self.prefs.quick.picker_layout != layout {
            self.prefs.quick.picker_layout = layout;
            self.save();
            cx.notify();
        }
    }

    pub fn set_primary_agent(&mut self, id: &str, cx: &mut Context<Self>) {
        self.prefs.primary_agent = Some(id.to_string());
        self.save();
        cx.notify();
    }

    /// The agent's recent picks (at most five, newest first) that its catalog
    /// resolves.
    pub fn recent_models(&self, agent_id: &str) -> Vec<&Model> {
        let models = self.models(agent_id);
        self.prefs
            .recent_models
            .get(agent_id)
            .into_iter()
            .flatten()
            .filter_map(|key| find_model(models, key))
            .collect()
    }

    /// Record an explicit pick of `key` (a selection key): first in the
    /// agent's recent picks and, when a mode is given, that mode's model.
    /// The one place that writes either; saves.
    pub fn note_pick(&mut self, agent_id: &str, mode: Option<&str>, key: &str) {
        let recent = self
            .prefs
            .recent_models
            .entry(agent_id.to_string())
            .or_default();
        recent.retain(|k| k != key);
        recent.insert(0, key.to_string());
        recent.truncate(RECENT_MODELS);
        if let Some(mode) = mode {
            self.prefs
                .mode_picks
                .entry(agent_id.to_string())
                .or_default()
                .insert(mode.to_string(), key.to_string());
        }
        self.save();
    }

    pub fn set_launch_mode(&mut self, mode: &str, cx: &mut Context<Self>) {
        self.prefs.launch_mode = mode.to_string();
        self.save();
        cx.notify();
    }

    pub fn set_launch_reasoning(&mut self, reasoning: &str, cx: &mut Context<Self>) {
        self.prefs.launch_reasoning = reasoning.to_string();
        self.save();
        cx.notify();
    }

    /// Pin or unpin a session (`_querymt/session/setPinned`), optimistically.
    pub fn set_pinned(
        &mut self,
        agent_id: &str,
        session_id: &str,
        pinned: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(rt) = self.runtime.get_mut(agent_id) else {
            return;
        };
        let Some(rpc) = rt.rpc.clone() else { return };
        for s in rt.sessions_mut(session_id) {
            s.pinned = pinned;
        }
        rt.begin_session_action(session_id);
        self.invalidate_reference_glance(&SessionKey::new(agent_id, session_id));
        cx.notify();
        let (agent_id, session_id) = (agent_id.to_string(), session_id.to_string());
        cx.spawn(async move |this, cx| {
            let result = rpc
                .request(
                    "_querymt/session/setPinned",
                    json!({ "session_id": session_id, "pinned": pinned }),
                )
                .await;
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.runtime.get_mut(&agent_id) else {
                    return;
                };
                let error = result.err().map(|err| {
                    for sess in rt.sessions_mut(&session_id) {
                        sess.pinned = !pinned;
                    }
                    let verb = if pinned { "pin" } else { "unpin" };
                    format!("Could not {verb} the session: {err}")
                });
                rt.end_session_action(&session_id, error);
                cx.notify();
            });
        })
        .detach();
    }

    /// Record an opened root session for the Sessions page's Recent group
    /// (desktop `rememberRecentSession`): forks, delegates and other children
    /// are never recorded.
    fn remember_recent_session(&mut self, agent_id: &str, session_id: &str) {
        const LIMIT: usize = 50;
        let root = self
            .session_summary(agent_id, session_id)
            .is_some_and(|s| s.root && s.fork_origin.is_none());
        let entry = (agent_id.to_string(), session_id.to_string());
        if !root || self.prefs.recent_sessions.first() == Some(&entry) {
            return;
        }
        let recent = &mut self.prefs.recent_sessions;
        recent.retain(|e| e != &entry);
        recent.insert(0, entry);
        recent.truncate(LIMIT);
        self.save();
    }

    /// Delete a session and its history (`session/delete`). Only offered when
    /// `initialize` advertised `sessionCapabilities.delete`.
    pub fn delete_session(&mut self, agent_id: &str, session_id: &str, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(agent_id) else {
            return;
        };
        let Some(rpc) = rt.rpc.clone().filter(|_| rt.can_delete_sessions) else {
            return;
        };
        rt.begin_session_action(session_id);
        cx.notify();
        let (agent_id, session_id) = (agent_id.to_string(), session_id.to_string());
        cx.spawn(async move |this, cx| {
            let result = rpc
                .request("session/delete", json!({ "sessionId": session_id }))
                .await;
            let _ = this.update(cx, |s, cx| {
                if result.is_ok() {
                    let before = s.prefs.recent_sessions.len();
                    s.prefs
                        .recent_sessions
                        .retain(|(a, id)| a != &agent_id || id != &session_id);
                    if s.prefs.recent_sessions.len() != before {
                        s.save();
                    }
                }
                let Some(rt) = s.runtime.get_mut(&agent_id) else {
                    return;
                };
                match result {
                    Ok(_) => {
                        rt.end_session_action(&session_id, None);
                        rt.sessions.retain(|x| x.id != session_id);
                        let id = session_id.to_ascii_lowercase();
                        rt.delegate_references.sessions.remove(&id);
                        rt.delegate_references.glances.remove(&id);
                        rt.delegate_references.glance_revisions.remove(&id);
                        rt.delegate_references.wanted.remove(&id);
                        rt.delegate_references.deleted.insert(id);
                        rt.children.remove(&session_id);
                        for list in rt.children.values_mut() {
                            list.sessions.retain(|x| x.id != session_id);
                        }
                        cx.emit(StoreEvent::Deleted(SessionKey::new(&agent_id, &session_id)));
                    }
                    Err(err) => rt.end_session_action(
                        &session_id,
                        Some(format!("Could not delete the session: {err}")),
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Direct children of a session (forks and worktree children; the agent
    /// leaves delegates out), via `session/list` with the `children` scope.
    pub fn load_children(&mut self, agent_id: &str, parent_id: &str, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(agent_id) else {
            return;
        };
        let Some(rpc) = rt.rpc.clone().filter(|_| rt.is_connected()) else {
            return;
        };
        let list = rt.children.entry(parent_id.to_string()).or_default();
        if list.loading {
            return;
        }
        list.loading = true;
        list.error = None;
        cx.notify();
        let (generation, agent_id, parent_id) =
            (rt.generation, agent_id.to_string(), parent_id.to_string());
        let task = cx.spawn(async move |this, cx| {
            let meta =
                json!({ "session_scope": "children", "querymt": { "parentSessionId": parent_id } });
            let result = titles::read_catalog(&this, &agent_id, generation, cx, || {
                fetch_session_pages(&rpc, &agent_id, Some(meta.clone()), CHILD_PAGES)
            })
            .await;
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.live(&agent_id, generation) else {
                    return;
                };
                let list = rt.children.entry(parent_id.clone()).or_default();
                list.loading = false;
                match result {
                    Ok(mut children) => {
                        children.retain(|c| {
                            c.parent.as_deref() == Some(parent_id.as_str())
                                && c.fork_origin.as_deref() != Some("delegation")
                        });
                        children.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                        list.sessions = children;
                        list.loaded = true;
                    }
                    Err(err) => list.error = Some(format!("Could not load child sessions: {err}")),
                }
                cx.notify();
            });
        });
        rt.tasks.push(task);
        rt.tasks.retain(|t| !t.is_ready());
    }

    /// A model picked for new sessions in `mode` (a selection key): the
    /// mode's model, a recent pick, and the model last chosen for new
    /// sessions.
    pub fn choose_launch_model(
        &mut self,
        agent_id: &str,
        mode: &str,
        key: String,
        cx: &mut Context<Self>,
    ) {
        self.prefs
            .launch_models
            .insert(agent_id.to_string(), key.clone());
        self.note_pick(agent_id, Some(mode), &key);
        cx.notify();
    }

    pub fn set_schedule_timezone(&mut self, zone: String) {
        if self.prefs.schedule_timezone != zone {
            self.prefs.schedule_timezone = zone;
            self.save();
        }
    }

    /// Save a workspace folder (already validated), first in the list.
    /// Returns false when it was saved before.
    pub fn add_workspace(&mut self, path: String, cx: &mut Context<Self>) -> bool {
        if self.prefs.workspaces.contains(&path) {
            return false;
        }
        self.prefs.workspaces.insert(0, path);
        self.save();
        cx.notify();
        true
    }

    /// Forget a saved workspace; the folder itself is untouched.
    pub fn remove_workspace(&mut self, path: &str, cx: &mut Context<Self>) {
        let before = self.prefs.workspaces.len();
        self.prefs.workspaces.retain(|w| w != path);
        if self.prefs.workspaces.len() != before {
            self.save();
            cx.notify();
        }
    }

    pub fn set_cwd(&mut self, cwd: String) {
        if self.prefs.cwd != cwd {
            self.prefs.cwd = cwd;
            self.save();
        }
    }

    pub fn set_dark(&mut self, dark: bool) {
        self.prefs.dark = Some(dark);
        self.save();
    }

    /// `None` follows the system appearance.
    pub fn set_theme_mode(&mut self, dark: Option<bool>, cx: &mut Context<Self>) {
        self.prefs.dark = dark;
        self.save();
        cx.notify();
    }

    pub fn update_prefs(&mut self, f: impl FnOnce(&mut Prefs), cx: &mut Context<Self>) {
        f(&mut self.prefs);
        self.save();
        cx.notify();
    }

    /// Forget everything this app stores (agent configurations, saved MCP
    /// servers with their secrets, and preferences) and start over like a fresh install. Sessions on the
    /// agents, provider sign-ins and project files are not touched.
    pub fn reset_app_data(&mut self, cx: &mut Context<Self>) {
        self.reset_with_seeds(seed_configs(cx), cx);
    }

    /// [`Self::reset_app_data`] over the given seeds. The preferences are
    /// replaced, so earlier dismissals no longer hide a seed.
    fn reset_with_seeds(&mut self, seeds: Vec<AgentConfig>, cx: &mut Context<Self>) {
        let ids: Vec<String> = self.runtime.keys().cloned().collect();
        for id in &ids {
            self.disconnect(id, cx);
        }
        self.runtime.clear();
        self.requests.clear();
        self.open_sessions = OpenSessions::default();
        self.launch = LaunchState::default();
        self.prefs = Prefs::default();
        // Back to not asked yet: nothing is reported until the setup page.
        #[cfg(not(target_family = "wasm"))]
        crate::telemetry::set_user_choice(false);
        // The channel is back to the build's: an offer found (or a check
        // started) under the old one no longer applies.
        #[cfg(not(target_family = "wasm"))]
        self.updates.invalidate();
        self.configs = seeds;
        self.forget_mcp_servers(cx);
        // Starts over like a fresh install, setup included.
        self.first_run = true;
        self.save();
        let auto: Vec<String> = self
            .configs
            .iter()
            .filter(|c| c.auto_start)
            .map(|c| c.id.clone())
            .collect();
        #[cfg(not(target_family = "wasm"))]
        self.forget_install_marks();
        for id in auto {
            // The process of the agent before the reset may still be exiting:
            // the new one starts when it is gone.
            #[cfg(not(target_family = "wasm"))]
            if self.still_exiting(&id) {
                self.connect_after_exit(&id, cx);
                continue;
            }
            self.connect(&id, cx);
        }
        cx.notify();
    }

    // ---- extension calls (mesh, auth) --------------------------------------

    /// Call an agent extension method; `then` runs on the store with the
    /// result. A connect or disconnect in between makes the answer moot: it
    /// then changes nothing (the new generation cleared the pending tag).
    fn ext(
        &mut self,
        id: &str,
        tag: &str,
        method: &'static str,
        params: Value,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &str, Result<Value, String>, &mut Context<Self>) + 'static,
    ) {
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        let Some(rpc) = rt.rpc.clone() else {
            rt.action_error = Some("The agent is not connected.".into());
            cx.notify();
            return;
        };
        rt.action_error = None;
        rt.pending.insert(tag.to_string());
        let (generation, id, tag) = (rt.generation, id.to_string(), tag.to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rpc.request(method, params).await;
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.live(&id, generation) else {
                    return;
                };
                rt.pending.remove(&tag);
                if let Err(err) = &result {
                    rt.action_error = Some(err.clone());
                }
                then(s, &id, result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn is_pending(&self, id: &str, tag: &str) -> bool {
        self.runtime
            .get(id)
            .is_some_and(|r| r.pending.contains(tag))
    }

    pub fn clear_action_error(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(rt) = self.runtime.get_mut(id) {
            rt.action_error = None;
            cx.notify();
        }
    }

    /// Ask the agent to rebuild its model catalog and answer with the rebuilt
    /// one, then take the list and its capabilities.
    pub fn refresh_models(&mut self, id: &str, cx: &mut Context<Self>) {
        self.load_models(id, ModelsRead::Rebuild, cx);
    }

    /// Re-read the agent's current model catalog (after `models/changed`).
    /// A read already in flight is followed by one more, so the last change
    /// is not missed; models, not sessions or capabilities, are re-read.
    pub fn reload_models(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        if rt.pending.contains("models") {
            rt.models_reload_queued = true;
            return;
        }
        self.load_models(id, ModelsRead::Current, cx);
    }

    fn load_models(&mut self, id: &str, read: ModelsRead, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        let Some(rpc) = rt.rpc.clone().filter(|_| rt.is_connected()) else {
            return;
        };
        let (generation, id) = (rt.generation, id.to_string());
        let seq = rt.begin_models_read();
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let models = match fetch_models(&rpc, read).await {
                Ok(models) => models,
                Err(err) => {
                    let _ = this.update(cx, |s, cx| {
                        if let Some(rt) = s.live(&id, generation) {
                            rt.log_warn(format!("Models unavailable: {err}"));
                            rt.end_models_read(seq);
                        }
                        s.after_models_read(&id, generation, cx);
                        cx.notify();
                    });
                    return;
                }
            };
            let models = models.hydrated(&rpc).await;
            let _ = this.update(cx, |s, cx| {
                if let Some(rt) = s.live(&id, generation) {
                    rt.apply_models_read(seq, models);
                    rt.end_models_read(seq);
                }
                s.after_models_read(&id, generation, cx);
                cx.notify();
            });
        });
        rt.tasks.retain(|t| !t.is_ready());
        rt.tasks.push(task);
    }

    /// Runs the read that a `models/changed` queued during the last one.
    fn after_models_read(&mut self, id: &str, generation: u64, cx: &mut Context<Self>) {
        if self
            .live(id, generation)
            .is_some_and(|rt| rt.models_reload_queued)
        {
            self.reload_models(id, cx);
        }
    }

    /// A credential changed: re-read the auth state, and every provider's
    /// account (the agent dropped its cached answers).
    pub fn after_auth_change(&mut self, id: &str, cx: &mut Context<Self>) {
        self.refresh_extras(id, cx);
        self.reload_accounts_after_auth_change(id, cx);
    }

    /// Re-fetch mesh, providers and profiles (not sessions/models).
    pub fn refresh_extras(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        let Some(rpc) = rt.rpc.clone().filter(|_| rt.is_connected()) else {
            return;
        };
        let has_mesh = rt
            .capabilities
            .as_ref()
            .and_then(|c| c.pointer("/features/mesh"))
            .and_then(Value::as_bool)
            == Some(true);
        let (generation, id) = (rt.generation, id.to_string());
        rt.pending.insert("extras".into());
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            load_extras(this.clone(), id.clone(), generation, rpc, has_mesh, cx).await;
            let _ = this.update(cx, |s, cx| {
                if let Some(rt) = s.runtime.get_mut(&id) {
                    rt.pending.remove("extras");
                }
                cx.notify();
            });
        });
        rt.tasks.retain(|t| !t.is_ready());
        rt.tasks.push(task);
    }

    pub fn create_invite(
        &mut self,
        id: &str,
        ttl: &str,
        max_uses: Option<u64>,
        mesh_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let mut params = json!({ "ttl": ttl });
        if let Some(n) = max_uses {
            params["max_uses"] = json!(n);
        }
        if let Some(name) = mesh_name.filter(|n| !n.trim().is_empty()) {
            params["mesh_name"] = json!(name);
        }
        // Not through `ext`: a failure belongs to the Invite dialog (which
        // keeps its choices), not to the page's error banner.
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        let Some(rpc) = rt.rpc.clone() else {
            rt.invite_error = Some("The agent is not connected.".into());
            cx.notify();
            return;
        };
        rt.invite_error = None;
        rt.pending.insert("invite".into());
        rt.invite_request += 1;
        let (generation, id, request) = (rt.generation, id.to_string(), rt.invite_request);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rpc.request("_querymt/mesh/createInvite", params).await;
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.live(&id, generation) else {
                    return;
                };
                // The dialog that asked was closed: the invite exists (its
                // row can show the link) but is not shown, nor its failure.
                let current = rt.invite_request == request;
                if current {
                    rt.pending.remove("invite");
                }
                match result {
                    Ok(v) => {
                        let url = v.get("url").and_then(Value::as_str).map(str::to_owned);
                        if let (Some(url), Some(invite)) =
                            (url.clone(), v.get("invite_id").and_then(Value::as_str))
                        {
                            rt.invite_links.insert(invite.to_owned(), url);
                        }
                        if current {
                            rt.last_invite = url;
                        }
                        s.refresh_extras(&id, cx);
                    }
                    Err(err) if current => rt.invite_error = Some(err),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A single-use invite named after this machine (its host name, as the
    /// agent reports it): what the Invite dialog creates.
    pub fn create_invite_here(&mut self, id: &str, ttl: &str, cx: &mut Context<Self>) {
        let name = self
            .runtime
            .get(id)
            .and_then(|rt| rt.mesh.as_ref())
            .and_then(|m| m.hostname.clone());
        self.create_invite(id, ttl, Some(1), name, cx);
    }

    /// Make the link of a pending invite the one to show again. Whether this
    /// app session created that invite (the agent's list has no links).
    pub fn show_invite_link(&mut self, id: &str, invite_id: &str, cx: &mut Context<Self>) -> bool {
        let Some(rt) = self.runtime.get_mut(id) else {
            return false;
        };
        let Some(url) = rt.invite_links.get(invite_id).cloned() else {
            return false;
        };
        rt.last_invite = Some(url);
        rt.invite_error = None;
        cx.notify();
        true
    }

    /// Forget the last create failure (the dialog was closed or retried).
    pub fn clear_invite_error(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(rt) = self.runtime.get_mut(id) {
            rt.invite_error = None;
            cx.notify();
        }
    }

    pub fn revoke_invite(&mut self, id: &str, invite_id: &str, cx: &mut Context<Self>) {
        let params = json!({ "invite_id": invite_id });
        self.ext(
            id,
            &format!("revoke:{invite_id}"),
            "_querymt/mesh/revokeInvite",
            params,
            cx,
            |s, id, _, cx| s.refresh_extras(id, cx),
        );
    }

    /// Forget the shown invite, and the answer of one still being created:
    /// the Invite dialog closed or opens afresh.
    pub fn dismiss_invite(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(rt) = self.runtime.get_mut(id) {
            rt.last_invite = None;
            rt.invite_request += 1;
            rt.pending.remove("invite");
            cx.notify();
        }
    }

    pub fn set_api_key(&mut self, id: &str, provider: &str, key: String, cx: &mut Context<Self>) {
        let params = json!({ "provider": provider, "api_key": key });
        self.ext(
            id,
            &format!("key:{provider}"),
            "_querymt/auth/setApiToken",
            params,
            cx,
            |s, id, _, cx| s.after_auth_change(id, cx),
        );
    }

    pub fn clear_api_key(&mut self, id: &str, provider: &str, cx: &mut Context<Self>) {
        let params = json!({ "provider": provider });
        self.ext(
            id,
            &format!("key:{provider}"),
            "_querymt/auth/clearApiToken",
            params,
            cx,
            |s, id, _, cx| s.after_auth_change(id, cx),
        );
    }

    /// Preferred credential source (`querymt/auth/setMethod`); `auto` clears it.
    pub fn set_auth_method(
        &mut self,
        id: &str,
        provider: &str,
        method: &str,
        cx: &mut Context<Self>,
    ) {
        let params = json!({ "provider": provider, "method": if method == "auto" { Value::Null } else { json!(method) } });
        self.ext(
            id,
            &format!("method:{provider}"),
            "_querymt/auth/setMethod",
            params,
            cx,
            |s, id, _, cx| s.after_auth_change(id, cx),
        );
    }

    pub fn logout_provider(&mut self, id: &str, provider: &str, cx: &mut Context<Self>) {
        let params = json!({ "provider": provider });
        self.ext(
            id,
            &format!("oauth:{provider}"),
            "_querymt/auth/logout",
            params,
            cx,
            |s, id, _, cx| s.after_auth_change(id, cx),
        );
    }

    /// Start OAuth: opens the authorization URL; redirect flows then wait for a pasted code.
    pub fn start_oauth(&mut self, id: &str, provider: &str, cx: &mut Context<Self>) {
        let provider_name = provider.to_string();
        let params = json!({ "provider": provider });
        self.ext(
            id,
            &format!("oauth:{provider}"),
            "_querymt/auth/start",
            params,
            cx,
            move |s, id, res, cx| {
                let Ok(v) = res else { return };
                if let Some(url) = v.get("authorization_url").and_then(Value::as_str) {
                    cx.open_url(url);
                }
                let flow_id = v
                    .get("flow_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let needs_code = v.get("flow_kind").and_then(Value::as_str) != Some("device_poll");
                if let Some(rt) = s.runtime.get_mut(id) {
                    rt.oauth = Some(OAuthFlow {
                        provider: provider_name,
                        flow_id,
                        needs_code,
                    });
                }
            },
        );
    }

    /// Finish OAuth with the pasted callback URL/code (empty for device flows).
    pub fn complete_oauth(&mut self, id: &str, response: String, cx: &mut Context<Self>) {
        let Some(flow) = self.runtime.get(id).and_then(|r| r.oauth.clone()) else {
            return;
        };
        let params = json!({ "flow_id": flow.flow_id, "response": response });
        let tag = format!("oauth:{}", flow.provider);
        self.ext(
            id,
            &tag,
            "_querymt/auth/complete",
            params,
            cx,
            |s, id, res, cx| {
                if res.is_ok()
                    && let Some(rt) = s.runtime.get_mut(id)
                {
                    rt.oauth = None;
                }
                s.after_auth_change(id, cx);
            },
        );
    }

    pub fn cancel_oauth(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(rt) = self.runtime.get_mut(id) {
            rt.oauth = None;
            cx.notify();
        }
    }

    // ---- connection lifecycle ----------------------------------------------

    pub fn connect(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(config) = self.config(id).cloned() else {
            return;
        };
        let config_id = config.id.clone();
        // The old process of this agent holds its mesh identity until it has
        // exited: no second one is started beside it. Files being replaced by
        // an install must not be started either. A WebSocket agent has no
        // process of ours to wait for.
        #[cfg(not(target_family = "wasm"))]
        if matches!(config.endpoint, Endpoint::Process { .. }) {
            let refusal = if self.installing() {
                Some((
                    "An update is being installed; the agent starts again when it is done.",
                    "Not starting: an update is being installed.",
                ))
            } else if self.still_exiting(id) {
                Some((
                    "The previous process has not exited yet; try again in a moment.",
                    "Not starting: the previous process has not exited yet.",
                ))
            } else {
                None
            };
            if let Some((shown, logged)) = refusal {
                let rt = self.runtime.entry(id.to_string()).or_default();
                rt.action_error = Some(shown.into());
                rt.log_warn(logged);
                cx.notify();
                return;
            }
        }
        let developer = self.prefs.developer_mode;
        let telemetry = self.telemetry_enabled();
        let target = config.target(telemetry);
        // A new connection generation: what the old one advertised is stale.
        self.early_commands.clear_agent(id);
        let rt = self.runtime.entry(id.to_string()).or_default();
        rt.wire.set_enabled(developer);
        if let Some(rpc) = rt.rpc.take() {
            rpc.close();
        }
        rt.tasks.clear();
        mesh_access::connection_replaced(&mut rt.sharing);
        rt.generation += 1;
        rt.delegate_references = DelegateReferences::default();
        rt.title_order = titles::TitleOrder::default();
        // Actions in flight belonged to the old connection.
        rt.pending.clear();
        // So did recipe downloads it reported: the model list says what still runs.
        rt.recipes = Default::default();
        rt.remote_usage_wake = None;
        let generation = rt.generation;
        rt.schedules = Default::default();
        rt.providers_loaded = false;
        rt.providers_error = None;
        rt.models_loaded = false;
        rt.state = ConnState::Connecting;
        rt.pid = None;
        rt.exit = None;
        rt.started_telemetry = telemetry;
        rt.log(format!("Connecting to {}…", config.endpoint_label()));
        cx.notify();

        let id = id.to_string();
        // Connect → initialize → details (capabilities, models, catalog, mesh).
        let connect_span = tracing::info_span!(
            "agent.connect",
            agent.id = %id,
            agent.endpoint = %config.endpoint_label(),
        );
        let task = cx.spawn(async move |this, cx| { async move {
            let conn = match transport::connect(target)
                .instrument(tracing::info_span!("transport.connect"))
                .await
            {
                Ok(conn) => conn,
                Err(err) => {
                    let _ = this.update(cx, |s, cx| s.fail(&id, generation, err, cx));
                    return;
                }
            };
            let rpc = RpcClient::new(conn.outgoing.clone());
            let reader = {
                let (rpc, id, this, incoming) = (rpc.clone(), id.clone(), this.clone(), conn.incoming);
                cx.spawn(async move |cx| {
                    while let Ok(inbound) = incoming.recv().await {
                        match inbound {
                            Inbound::Message(text) => {
                                if let Some(incoming) = rpc.handle(&text) {
                                    let _ = this.update(cx, |s, cx| s.on_incoming(&id, generation, incoming, cx));
                                }
                            }
                            Inbound::Log(line) => {
                                let _ = this.update(cx, |s, cx| {
                                    if let Some(rt) = s.live(&id, generation) {
                                        rt.log_agent(&line);
                                        cx.notify();
                                    }
                                });
                            }
                            Inbound::Note(line) => {
                                let _ = this.update(cx, |s, cx| {
                                    if let Some(rt) = s.live(&id, generation) {
                                        rt.log(line);
                                        cx.notify();
                                    }
                                });
                            }
                            Inbound::Closed(reason) => {
                                rpc.fail_all(&reason);
                                let _ = this.update(cx, |s, cx| s.fail(&id, generation, reason, cx));
                                break;
                            }
                        }
                    }
                })
            };
            let ok = this
                .update(cx, |s, _| {
                    let Some(rt) = s.live(&id, generation) else { return false };
                    rpc.set_wire_log(rt.wire.clone());
                    rt.rpc = Some(rpc.clone());
                    rt.pid = conn.pid;
                    rt.exit = conn.exit;
                    rt.tasks.push(reader);
                    true
                })
                .unwrap_or(false);
            if !ok {
                rpc.close();
                return;
            }

            let init = rpc
                .request(
                    "initialize",
                    json!({
                        "protocolVersion": 1,
                        "clientInfo": { "name": "QueryMT GPUI", "version": crate::util::APP_VERSION },
                        // `session.compaction`: the agent sends ID-addressed
                        // `compaction_update` / `compaction_summary_chunk` only when advertised.
                        // `_meta.querymt.sessionLoadSnapshot.epoch` (as the desktop app): the
                        // transcript is built from the `session/load` snapshot, so the agent
                        // skips the historical `session/update` replay.
                        // `plan` (the todo list as `plan_update`) and `subagents`
                        // (`subagent_update`, tool-call session links): the session
                        // reducer is tested against exactly these shapes.
                        "clientCapabilities": {
                            "fs": {},
                            "terminal": false,
                            "plan": {},
                            "subagents": {},
                            "session": { "compaction": {} },
                            "elicitation": { "form": {} },
                            "_meta": { "querymt": { "sessionLoadSnapshot": { "epoch": 1 } } },
                        },
                    }),
                )
                .await;
            let init = match init {
                Ok(init) => init,
                Err(err) => {
                    rpc.close();
                    let _ = this.update(cx, |s, cx| s.fail(&id, generation, format!("initialize failed: {err}"), cx));
                    return;
                }
            };
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.live(&id, generation) else { return };
                let info = init.get("agentInfo");
                rt.agent_title = info
                    .and_then(|i| i.get("title").or_else(|| i.get("name")))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                rt.agent_version = info.and_then(|i| i.get("version")).and_then(Value::as_str).map(str::to_owned);
                rt.worktrees = launch::worktree_support(&init);
                rt.peer_profiles.clear();
                rt.can_delete_sessions = init
                    .pointer("/agentCapabilities/sessionCapabilities/delete")
                    .is_some_and(|d| !d.is_null() && d.as_bool() != Some(false));
                rt.can_fork_sessions = init
                    .pointer("/agentCapabilities/sessionCapabilities/fork")
                    .is_some_and(|d| !d.is_null() && d.as_bool() != Some(false));
                rt.state = ConnState::Connected;
                rt.connected_at = Some(now_ms());
                #[cfg_attr(target_family = "wasm", allow(unused_mut))]
                let mut reconnected = std::mem::take(&mut rt.reconnect_attempt) > 0;
                rt.log(format!(
                    "Initialized {} {}",
                    rt.agent_title.as_deref().unwrap_or("agent"),
                    rt.agent_version.as_deref().unwrap_or("")
                ));
                // A mesh switch that restarted this agent is over; the open
                // sessions were cut off by it like by a dropped connection.
                #[cfg(not(target_family = "wasm"))]
                {
                    reconnected |= s.mesh_restart_done(&id);
                    // So is an install that stopped the agent: it carries no
                    // restart record, but cut the sessions off just the same.
                    reconnected |= s.take_install_reload(&id);
                }
                // The live updates of the open sessions were lost with the
                // old connection: load them again on the new one.
                s.rebind_sessions(&id, reconnected, cx);
                cx.notify();
            });
            load_details(this.clone(), id.clone(), generation, rpc, cx).await;
        }.instrument(connect_span).await });
        if let Some(rt) = self.runtime.get_mut(&config_id) {
            rt.tasks.push(task);
        }
    }

    /// Disconnect a local agent and keep what tells when its process has
    /// exited in [`Self::exiting`], so a caller that starts it again (or
    /// replaces its files) can wait for the old one to go first. Nothing is
    /// kept when there is no process of ours to wait for.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn stop_process(&mut self, id: &str, cx: &mut Context<Self>) {
        // Take the signal first: `disconnect` forgets it.
        if let Some(exit) = self.runtime.get_mut(id).and_then(|rt| rt.exit.take()) {
            self.exiting.push((id.to_string(), exit));
        }
        self.disconnect(id, cx);
    }

    /// Start agent `id` once the process it had has exited: the old one holds
    /// the agent's mesh identity, so `connect` would refuse now. The agent
    /// shows as connecting meanwhile. Any connect or disconnect of the agent in
    /// between makes this moot (its generation moves on), and a process that
    /// does not exit in time fails the agent instead.
    #[cfg(not(target_family = "wasm"))]
    fn connect_after_exit(&mut self, id: &str, cx: &mut Context<Self>) {
        let waits: Vec<_> = self
            .exiting
            .iter()
            .filter(|(agent, _)| agent == id)
            .cloned()
            .collect();
        let rt = self.runtime.entry(id.to_string()).or_default();
        rt.generation += 1;
        rt.state = ConnState::Connecting;
        rt.log("Waiting for the previous process to exit…");
        let generation = rt.generation;
        let wait = cx
            .background_executor()
            .spawn(updates::wait_exits(waits, updates::STOP_TIMEOUT));
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let still_running = wait.await;
            let _ = this.update(cx, |s, cx| {
                if s.live(&id, generation).is_none() {
                    return;
                }
                if still_running.is_empty() {
                    s.connect(&id, cx);
                } else {
                    s.fail(
                        &id,
                        generation,
                        "The previous process did not exit in time.".into(),
                        cx,
                    );
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Whether a process of agent `id` that was stopped is still running.
    /// Forgets the ones that have exited.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn still_exiting(&mut self, id: &str) -> bool {
        self.exiting.retain(|(_, exit)| !exit.has_exited());
        self.exiting.iter().any(|(agent, _)| agent == id)
    }

    pub fn disconnect(&mut self, id: &str, cx: &mut Context<Self>) {
        self.early_commands.clear_agent(id);
        if let Some(rt) = self.runtime.get_mut(id) {
            rt.generation += 1;
            rt.delegate_references = DelegateReferences::default();
            rt.title_order = titles::TitleOrder::default();
            // Actions in flight belonged to the old connection.
            rt.pending.clear();
            rt.recipes = Default::default();
            rt.remote_usage_wake = None;
            rt.reconnect_attempt = 0;
            if let Some(rpc) = rt.rpc.take() {
                rpc.close();
            }
            rt.tasks.clear();
            mesh_access::connection_replaced(&mut rt.sharing);
            rt.state = ConnState::Idle;
            rt.pid = None;
            rt.exit = None;
            rt.log("Disconnected.");
            // Whatever a mesh switch was waiting for, it is not this agent
            // coming back (`set_mesh_enabled` records its restart after the
            // stop).
            #[cfg(not(target_family = "wasm"))]
            self.mesh_restart_done(id);
            // Nor is a join waiting for that restart.
            self.join_agent_stopped(id, cx);
            self.retire_requests(id);
            self.rebind_sessions(id, false, cx);
            cx.notify();
        }
    }

    /// Re-fetch capabilities, models, sessions and mesh status of a connected agent.
    pub fn refresh(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        let Some(rpc) = rt.rpc.clone().filter(|_| rt.is_connected()) else {
            return;
        };
        let (generation, id) = (rt.generation, id.to_string());
        rt.busy = true;
        cx.notify();
        let task =
            cx.spawn(async move |this, cx| load_details(this, id, generation, rpc, cx).await);
        rt.tasks.retain(|t| !t.is_ready());
        rt.tasks.push(task);
    }

    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self.configs.iter().map(|c| c.id.clone()).collect();
        for id in ids {
            match self.state(&id) {
                ConnState::Connected => self.refresh(&id, cx),
                ConnState::Failed(_) => self.connect(&id, cx),
                _ => {}
            }
        }
    }

    // ---- session launch -----------------------------------------------------

    /// `session/new` → optional model selection → `session/prompt` (not
    /// awaited). The task resolves to the new session, which only the caller
    /// shows; dropping the task cancels the launch (`Task` is `#[must_use]`,
    /// so an ignored launch is a compile warning).
    pub fn launch(
        &mut self,
        request: launch::LaunchRequest,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<OpenSession>, launch::LaunchError>> {
        let launch::LaunchRequest {
            agent_id,
            cwd,
            prompt,
            attachments,
            placement,
            model,
            reasoning,
            mode,
            mcp: selection,
        } = request;
        let agent_id = agent_id.as_str();
        let Some(rpc) = self.runtime.get(agent_id).and_then(|r| r.rpc.clone()) else {
            return Task::ready(Err(launch::LaunchError::NotConnected));
        };
        let mode = mode.unwrap_or_else(|| self.prefs.mode().to_string());
        let model = self
            .model_to_launch(agent_id, &mode, model.as_deref())
            .cloned();
        // A mesh peer creates the session through the agent and owns it; this
        // machine creates it with `session/new`, in a worktree when chosen.
        let target = placement.target.clone();
        let (method, remote_params, local) = match &target {
            Some(node) => (
                "_querymt/remote/createSession",
                Some(launch::remote_session_params(
                    node,
                    &cwd,
                    placement.remote_profile.as_deref(),
                )),
                None,
            ),
            None => (
                "session/new",
                None,
                Some((
                    self.launch_profile(agent_id).to_string(),
                    self.worktree_for(agent_id, &placement),
                )),
            ),
        };
        // A session on a mesh peer never gets servers from this app. The
        // credential store is read in the task, off the UI thread.
        let mcp = self.mcp_snapshot_of(agent_id, selection.clone(), target.is_some());
        let remote = target.as_ref().map(|node| RemoteOwner {
            node_id: node.clone(),
            label: self
                .launch_targets(agent_id)
                .into_iter()
                .find(|t| t.node_id.as_ref() == Some(node))
                .map(|t| t.label),
            connected: true,
        });
        // A chosen peer profile may have been removed on the peer since it
        // was listed: check right before creating (desktop `launchSession`).
        let remote_launch = target.is_some();
        let profile_check = target.zip(placement.remote_profile).filter(|_| {
            self.runtime
                .get(agent_id)
                .is_some_and(|rt| rt.supports_method("querymt/profiles"))
        });
        let image_mode = self.prefs.image_send_mode;
        let reasoning = reasoning.unwrap_or_else(|| self.prefs.reasoning().to_string());
        self.set_cwd(cwd.clone());
        cx.notify();

        let agent_id = agent_id.to_string();
        cx.spawn(async move |this, cx| {
            use launch::LaunchError;
            async {
                if let Some((node, profile)) = profile_check {
                    let listed = launch::request_peer_profiles(&rpc, &node).await;
                    let _ = this.update(cx, |s, cx| {
                        s.store_peer_profiles(&agent_id, &node, &listed);
                        cx.notify();
                    });
                    if !listed.map_err(LaunchError::Create)?.iter().any(|p| p.id == profile) {
                        return Err(LaunchError::PeerProfileGone);
                    }
                }
                let mut left_out = Vec::new();
                let servers = if mcp.needs_build() {
                    let built = cx.background_spawn(async move { mcp.build() }).await;
                    left_out = built.unavailable;
                    built.servers
                } else {
                    Vec::new()
                };
                let params = match (local, remote_params) {
                    (Some((profile, worktree)), _) => {
                        launch::new_session_params(&cwd, &profile, worktree, servers)
                    }
                    (None, params) => params.unwrap_or(Value::Null),
                };
                let created = rpc
                    .request(method, params)
                    .await
                    .map_err(LaunchError::Create)?;
                let session_id = created
                    .get("sessionId")
                    .or_else(|| created.get("session_id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| LaunchError::Create("Agent did not return a session id.".into()))?
                    .to_string();
                let skipped = mcp_notice::from_response(&created);
                let _ = this.update(cx, |s, cx| {
                    if let Some(rt) = s.runtime.get_mut(&agent_id) {
                        mcp_notice::record(rt, &session_id, skipped, false);
                    }
                    // What was checked becomes the session's attached list,
                    // also the servers the request had to leave out.
                    if !remote_launch && !selection.is_empty() {
                        let key = SessionKey::new(&agent_id, &session_id);
                        s.attach_launched_mcp(&key, selection, left_out, cx);
                    }
                });
                // A worktree session runs in its checkout, not the folder.
                let cwd = launch::session_cwd(&created).unwrap_or(cwd);
                let log = |msg: String, cx: &mut AsyncApp| {
                    let agent_id = agent_id.clone();
                    let _ = this.update(cx, |s, _| {
                        if let Some(rt) = s.runtime.get_mut(&agent_id) {
                            rt.log_warn(msg);
                        }
                    });
                };
                // Order matters: mode → model → reasoning (the model can change reasoning choices).
                let mut options = config_options(&created);
                if let Some(list) = created.get("config_options").and_then(Value::as_array) {
                    options = list.clone();
                }
                match find_option(&options, &["mode"]) {
                    Some((id, values)) if values.iter().any(|v| v == &mode) => {
                        let params = json!({ "sessionId": session_id, "configId": id, "value": mode });
                        match rpc.request("session/set_config_option", params).await {
                            Ok(resp) => update_options(&mut options, &resp),
                            Err(err) => log(format!("Could not set mode {mode}: {err}"), cx),
                        }
                    }
                    _ => {
                        let has_mode = created
                            .pointer("/modes/availableModes")
                            .and_then(Value::as_array)
                            .is_some_and(|m| m.iter().any(|x| x.get("id").and_then(Value::as_str) == Some(&mode)));
                        if has_mode {
                            let params = json!({ "sessionId": session_id, "modeId": mode });
                            if let Err(err) = rpc.request("session/set_mode", params).await {
                                log(format!("Could not set mode {mode}: {err}"), cx);
                            }
                        }
                    }
                }
                if let Some(model) = &model {
                    let mut entry = model.raw.clone();
                    if let Some(obj) = entry.as_object_mut() {
                        obj.remove("availability");
                    }
                    let params = json!({
                        "sessionId": session_id, "configId": "model", "value": model.id,
                        "_meta": { "querymt": { "modelEntry": entry } },
                    });
                    match rpc.request("session/set_config_option", params).await {
                        Ok(resp) => update_options(&mut options, &resp),
                        Err(err) => log(format!("Could not select model {}: {err}", model.id), cx),
                    }
                }
                if reasoning != "auto" {
                    let aliases = ["thought_level", "reasoning", "reasoning_effort", "thought"];
                    match find_option(&options, &aliases) {
                        Some((id, values)) if values.iter().any(|v| v == &reasoning) => {
                            let params = json!({ "sessionId": session_id, "configId": id, "value": reasoning });
                            match rpc.request("session/set_config_option", params).await {
                                // The view is built from `options` below, so it must
                                // carry the applied level, not the pre-change `auto`.
                                Ok(resp) => apply_option_value(&mut options, &resp, &id, &reasoning),
                                Err(err) => log(format!("Could not set reasoning {reasoning}: {err}"), cx),
                            }
                        }
                        _ => log(format!("Reasoning effort {reasoning} is not offered for this model."), cx),
                    }
                }
                let first_prompt = prompt_content(&prompt, &attachments, image_mode);
                let session = this.update(cx, |s, cx| {
                    let mut view = SessionView::new(&agent_id, &session_id, &cwd, &prompt.chars().take(80).collect::<String>());
                    // Commands advertised since `session/new` go in first.
                    s.take_early_commands(&mut view);
                    view.apply_modes(created.get("modes"));
                    view.options = options.clone();
                    view.mode = Some(mode.clone());
                    view.model = model.as_ref().map(|m| m.id.clone());
                    view.model_node = model.as_ref().and_then(|m| m.node_id.clone());
                    let session = s.adopt(view, cx);
                    // The prompt resolves when the turn ends; it keeps running in the background.
                    session.update(cx, |o, cx| o.start_prompt(&first_prompt, cx));
                    cx.notify();
                    session
                })
                .map_err(|_| LaunchError::Create("The app closed before the session started.".into()))?;
                let _ = this.update(cx, |s, cx| {
                    if let Some(rt) = s.runtime.get_mut(&agent_id) {
                        rt.sessions.insert(
                            0,
                            SessionSummary {
                                agent_id: agent_id.clone(),
                                id: session_id.clone(),
                                cwd: cwd.clone(),
                                title: prompt.chars().take(80).collect(),
                                phase: "running".into(),
                                root: true,
                                open: true,
                                lifecycle_known: true,
                                messages: 1,
                                remote: remote.clone(),
                                ..Default::default()
                            },
                        );
                    }
                    s.schedule_sessions_refresh(&agent_id, Duration::from_millis(1500), cx);
                });
                Ok(session)
            }
            .await
        })
    }

    // ---- session view -------------------------------------------------------

    /// The live entity of `key`; a dead index entry is pruned.
    fn live_session(&mut self, key: &SessionKey) -> Option<Entity<OpenSession>> {
        match self.open_sessions.hub.get(key)?.upgrade() {
            Some(entity) => Some(entity),
            None => {
                self.open_sessions.hub.remove(key);
                self.open_sessions.subs.remove(key);
                None
            }
        }
    }

    /// Some open session is waiting for its load response.
    fn any_session_loading(&self, cx: &App) -> bool {
        self.open_sessions
            .hub
            .values()
            .filter_map(WeakEntity::upgrade)
            .any(|session| session.read(cx).view.loading)
    }

    /// What `OpenSession`s of `agent_id` get to talk to the agent with.
    fn link_for(&self, agent_id: &str) -> Link {
        let rt = self.runtime.get(agent_id);
        let has = |method: &str| rt.is_some_and(|rt| rt.supports_method(method));
        let config = self.configs.iter().find(|c| c.id == agent_id);
        let agent_line = rt
            .map(|rt| {
                format!(
                    "{} ({}) · {} {}",
                    config.map_or(agent_id, |c| c.name.as_str()),
                    config.map(AgentConfig::endpoint_label).unwrap_or_default(),
                    rt.agent_title.as_deref().unwrap_or("unknown agent"),
                    rt.agent_version.as_deref().unwrap_or(""),
                )
            })
            .unwrap_or_default();
        let windowed = rt
            .and_then(|rt| rt.capabilities.as_ref())
            .and_then(|c| c.pointer("/features/session_history_window"))
            .and_then(Value::as_bool)
            == Some(true);
        Link {
            rpc: rt.and_then(|rt| rt.rpc.clone()),
            connected: rt.is_some_and(AgentRuntime::is_connected),
            generation: rt.map_or(0, |rt| rt.generation),
            caps: SessionCaps {
                can_control_run: rt.is_some_and(AgentRuntime::can_control_run),
                tool_content: has("querymt/session/toolContent"),
                undo: [
                    "querymt/session/undoStack",
                    "querymt/session/undo",
                    "querymt/session/redo",
                ]
                .iter()
                .all(|m| has(m)),
                discard_queued: has("querymt/session/discardQueuedInput"),
                history_window: windowed,
                mcp_replace: rt.is_some_and(AgentRuntime::can_replace_session_mcp),
                session_tools: has("querymt/session/tools"),
                remote_attach: has("querymt/remote/attachSession"),
            },
            agent_line,
        }
    }

    /// Give every live session of `agent_id` the agent's current link, and
    /// load each again when `reload` (their live updates were lost with the
    /// old connection).
    pub(crate) fn rebind_sessions(&mut self, agent_id: &str, reload: bool, cx: &mut Context<Self>) {
        let link = self.link_for(agent_id);
        let connected = link.connected;
        self.sync_mcp_snapshots(cx);
        let live: Vec<Entity<OpenSession>> = self
            .open_sessions
            .hub
            .values()
            .filter_map(WeakEntity::upgrade)
            .filter(|session| session.read(cx).key.agent.as_str() == agent_id)
            .collect();
        for session in live {
            let link = link.clone();
            session.update(cx, |o, cx| {
                o.rebind(link, cx);
                if reload {
                    o.reload(cx);
                }
            });
        }
        if connected {
            // A change whose answer was lost with the old connection.
            self.continue_mcp_agent(agent_id, cx);
        }
    }

    /// Read the open session `key`, if it is open.
    pub(crate) fn with_session<R>(
        &self,
        key: &SessionKey,
        cx: &App,
        read: impl FnOnce(&SessionView) -> R,
    ) -> Option<R> {
        let session = self.open_sessions.hub.get(key)?.upgrade()?;
        Some(read(&session.read(cx).view))
    }

    /// Entity for `view`, indexed weakly and heard by the store.
    fn adopt(&mut self, view: SessionView, cx: &mut Context<Self>) -> Entity<OpenSession> {
        let key = SessionKey::new(&view.agent_id, &view.session_id);
        let link = self.link_for(key.agent.as_str());
        let mcp = self.mcp_snapshot(&key);
        // An inventory kept from an earlier opening may be stale: read anew.
        self.mcp_live.tools.forget(&key);
        let session = cx.new(|_| OpenSession::new(view, link, mcp));
        self.open_sessions
            .hub
            .insert(key.clone(), session.downgrade());
        let subscription = cx.subscribe(&session, |this, session, event: &OpenSessionEvent, cx| {
            this.on_session_event(&session, event, cx)
        });
        self.open_sessions.subs.insert(key, subscription);
        session
    }

    /// The session for `target`: the one that is already open, or a new one
    /// loaded from the agent. The caller holds the returned handle for as long
    /// as it shows the session.
    #[must_use]
    pub(crate) fn open(
        &mut self,
        target: SessionRef,
        cx: &mut Context<Self>,
    ) -> Entity<OpenSession> {
        let SessionRef { key, cwd, title } = target;
        if let Some(existing) = self.live_session(&key) {
            // Shared, not loaded again, unless its last load failed.
            if existing.read(cx).view.error.is_some() {
                let link = self.link_for(key.agent.as_str());
                existing.update(cx, |o, cx| {
                    o.rebind(link, cx);
                    o.reload(cx);
                });
            }
            return existing;
        }
        let (agent_id, session_id) = (key.agent.as_str(), key.session.as_str());
        self.remember_recent_session(agent_id, session_id);
        let mut view = SessionView::new(agent_id, session_id, &cwd, &title);
        // Before the load: a later load or update applies on top of them.
        self.take_early_commands(&mut view);
        if let Some(s) = self
            .runtime
            .get(agent_id)
            .and_then(|rt| rt.sessions.iter().find(|s| s.id == session_id))
        {
            view.phase = s.phase.clone();
        }
        if self
            .runtime
            .get(agent_id)
            .is_some_and(AgentRuntime::is_connected)
        {
            crate::telemetry::mark_session_open(session_id);
        }
        let session = self.adopt(view, cx);
        session.update(cx, |o, cx| o.load(cx));
        cx.notify();
        session
    }

    /// What an open session tells the store: its turn ended, its load ended,
    /// or the user stopped it.
    fn on_session_event(
        &mut self,
        session: &Entity<OpenSession>,
        event: &OpenSessionEvent,
        cx: &mut Context<Self>,
    ) {
        let key = session.read(cx).key.clone();
        let (agent_id, session_id) = (key.agent.as_str(), key.session.as_str());
        match event {
            OpenSessionEvent::TurnFinished { error, limits } => {
                if let (Some(err), Some(rt)) = (error, self.runtime.get_mut(agent_id)) {
                    rt.log_error(format!("Prompt failed: {err}"));
                }
                if let Some(limits) = limits {
                    let title = match self.quota_host(session, cx) {
                        Some(host) => format!("Usage limit reached on {host}"),
                        None => "Usage limit reached".to_string(),
                    };
                    let lines = mesh_access::exhausted_lines(limits, now_ms());
                    session.update(cx, |o, cx| {
                        o.view.push_notice_card(title, lines);
                        cx.notify();
                    });
                }
                self.schedule_sessions_refresh(agent_id, Duration::from_millis(300), cx);
                // The turn used the provider's budget, unless the session
                // runs on a mesh peer (on the peer's account).
                if self
                    .session_summary(agent_id, session_id)
                    .is_none_or(|s| s.remote.is_none())
                {
                    self.refresh_accounts_after_turn(agent_id, cx);
                }
                self.pump_mcp(&key, cx);
            }
            OpenSessionEvent::Idle => self.pump_mcp(&key, cx),
            OpenSessionEvent::Loaded { skipped_mcp, title } => {
                if let Some(title) = title {
                    self.project_catalog_title(
                        &key,
                        title.value.as_deref(),
                        title.updated_at.as_deref(),
                    );
                    cx.notify();
                }
                if let (Some(servers), Some(rt)) = (skipped_mcp, self.runtime.get_mut(agent_id)) {
                    mcp_notice::record(rt, session_id, servers.clone(), false);
                }
                self.refresh_delegates(&key, cx);
                if skipped_mcp.is_some() {
                    // The load answered: servers attached here go to the agent,
                    // else the inventory is read (design D10).
                    self.after_load_mcp(&key, cx);
                }
            }
            OpenSessionEvent::McpLeftOut { unavailable } => {
                self.mcp.set_unavailable(&key, unavailable.clone());
            }
            OpenSessionEvent::ModeChanged { mode, before } => {
                self.follow_mode(session, mode, before, cx)
            }
            OpenSessionEvent::Cancelled => self.cancel_session_requests(&key, cx),
        }
        cx.notify();
    }

    /// The machine that refused `session`'s prompt for a usage limit: the
    /// session's owner, else the node serving its model.
    fn quota_host(&self, session: &Entity<OpenSession>, cx: &App) -> Option<String> {
        let open = session.read(cx);
        let (agent_id, session_id) = (open.key.agent.as_str(), open.key.session.as_str());
        self.session_summary(agent_id, session_id)
            .and_then(|s| s.remote.as_ref())
            .map(RemoteOwner::name)
            .or_else(|| {
                let node = open.view.model_node.as_deref()?;
                let rt = self.runtime.get(agent_id)?;
                let label = rt.models.iter().find_map(|m| {
                    (m.node_id.as_deref() == Some(node))
                        .then(|| m.node.clone())
                        .flatten()
                });
                Some(label.unwrap_or_else(|| rt.peer_name(node)))
            })
    }

    /// The model of `view`, with a node only when it is not the agent's own
    /// machine.
    pub fn session_model_key(&self, view: &SessionView) -> Option<String> {
        let own = self
            .runtime(&view.agent_id)
            .and_then(|rt| rt.mesh.as_ref())
            .and_then(|m| m.peer_id.as_deref());
        let node = view.model_node.as_deref().filter(|n| Some(*n) != own);
        Some(model_key(view.model.as_deref()?, node))
    }

    /// The model of `view` in its agent's catalog.
    pub fn session_model(&self, view: &SessionView) -> Option<&Model> {
        find_model(self.models(&view.agent_id), &self.session_model_key(view)?)
    }

    /// Revert the workspace of `session` to before the user turn `message_id`
    /// (and every later turn), then reload the transcript.
    pub fn undo_workspace_to(
        &mut self,
        session: &Entity<OpenSession>,
        message_id: String,
        cx: &mut Context<Self>,
    ) {
        self.invalidate_reference_glance(&session.read(cx).key);
        let blocked = self.fork_pending_for(session.read(cx).key.agent.as_str());
        session.update(cx, |o, cx| o.undo_to(message_id, blocked, cx));
    }

    /// Re-apply the most recently undone turn (`querymt/session/redo`).
    pub fn redo_workspace(&mut self, session: &Entity<OpenSession>, cx: &mut Context<Self>) {
        self.invalidate_reference_glance(&session.read(cx).key);
        let blocked = self.fork_pending_for(session.read(cx).key.agent.as_str());
        session.update(cx, |o, cx| o.redo(blocked, cx));
    }

    /// Send a prompt to `session`. While a turn runs on an agent with turn
    /// control, `delivery` (steer or queue) picks the QueryMT extension.
    pub fn send_prompt(
        &mut self,
        session: &Entity<OpenSession>,
        text: String,
        attachments: Vec<Attachment>,
        delivery: Delivery,
        cx: &mut Context<Self>,
    ) {
        let image_mode = self.prefs.image_send_mode;
        session.update(cx, |o, cx| {
            o.send(text, attachments, delivery, image_mode, cx)
        });
    }

    /// Change a config option of `session` (`session/set_config_option`);
    /// an empty `config_id` means the mode of an agent that only has
    /// `session/set_mode`. For `model`, `value` is a selection key
    /// ([`model_key`]), so the model on the chosen machine is sent.
    pub fn set_session_option(
        &mut self,
        session: &Entity<OpenSession>,
        config_id: &str,
        value: &str,
        cx: &mut Context<Self>,
    ) {
        let agent_id = session.read(cx).key.agent.to_string();
        if session.read(cx).link().rpc.is_none() {
            return;
        }
        let mode_option = session.read(cx).view.mode_option().map(|o| o.id.clone());
        let is_mode = config_id.is_empty() || mode_option.as_deref() == Some(config_id);
        if config_id == "model" {
            // The model control is busy while a mode change is unconfirmed:
            // a pick always belongs to the confirmed mode.
            if self.mode_change_pending(&session.read(cx).view) {
                return;
            }
            let model = find_model(self.models(&agent_id), value).cloned();
            if let Some(model) = model {
                // A pick: the mode's model and a recent pick.
                self.apply_session_model(session, model, true, cx);
                return;
            }
        }
        let before = if is_mode {
            let reported = self.session_model_key(&session.read(cx).view);
            session.update(cx, |o, _| o.leave_mode(reported))
        } else {
            None
        };
        // A mode change the user makes follows with the model; one without
        // a known model has nothing to return to.
        let follow = before.or_else(|| is_mode.then(String::new));
        session.update(cx, |o, cx| o.set_option(config_id, value, None, follow, cx));
    }

    /// Whether a mode change of the session is unconfirmed (its model
    /// control is busy until then).
    pub fn mode_change_pending(&self, view: &SessionView) -> bool {
        view.mode_change_pending()
    }

    /// Change a session's model. `pick`: it is an explicit pick, so it is
    /// the mode's model and a recent pick; the switch that follows a mode
    /// change writes no preference.
    fn apply_session_model(
        &mut self,
        session: &Entity<OpenSession>,
        model: Model,
        pick: bool,
        cx: &mut Context<Self>,
    ) {
        let key = model.key();
        if pick {
            let o = session.read(cx);
            let (agent_id, mode) = (o.key.agent.to_string(), o.view.mode.clone());
            self.note_pick(&agent_id, mode.as_deref(), &key);
            cx.notify();
        }
        // The session's memory of the mode takes the model once the agent
        // confirms it (`OpenSession::set_option`).
        session.update(cx, |o, cx| {
            o.set_option("model", &key, Some(model), None, cx)
        });
    }

    /// The agent confirmed a mode change the user made: end the session on
    /// the app's target, whatever model the agent moved it to: the model it
    /// last had in `mode`, else the mode's pick, else `before`, the model it
    /// had (mode-models). Writes no preference.
    fn follow_mode(
        &mut self,
        session: &Entity<OpenSession>,
        mode: &str,
        before: &str,
        cx: &mut Context<Self>,
    ) {
        let o = session.read(cx);
        if o.view.mode.as_deref() != Some(mode) || o.link().rpc.is_none() {
            return;
        }
        let agent_id = o.key.agent.to_string();
        let models = self.models(&agent_id);
        let current = self.session_model_key(&o.view);
        let pending = o.view.pending_options.contains("model");
        let target = o
            .mode_model(mode)
            .and_then(|key| find_model_exact(models, key))
            .or_else(|| self.mode_pick(&agent_id, mode))
            .or_else(|| {
                (!before.is_empty())
                    .then(|| find_model_exact(models, before))
                    .flatten()
            })
            .cloned();
        let Some(target) = target else { return };
        // With a model change still unconfirmed, the target must supersede
        // it (it waits and is sent unless the session ends on it anyway).
        if !pending && current.as_deref() == Some(target.key().as_str()) {
            return;
        }
        self.apply_session_model(session, target, false, cx);
    }

    /// Resolve / archive flags (`_querymt/session/setLifecycle`), optimistically.
    pub fn set_lifecycle(
        &mut self,
        agent_id: &str,
        session_id: &str,
        resolved: Option<bool>,
        archived: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let Some(rt) = self.runtime.get_mut(agent_id) else {
            return;
        };
        let Some(rpc) = rt.rpc.clone() else { return };
        // Previous state of every loaded copy, restored if the agent refuses.
        let mut previous = None;
        for s in rt.sessions_mut(session_id) {
            previous.get_or_insert((s.resolved, s.archived, s.lifecycle_known));
            if let Some(r) = resolved {
                s.resolved = r;
            }
            if let Some(a) = archived {
                s.archived = a;
            }
            s.open = !s.resolved && !s.archived;
            s.lifecycle_known = true;
        }
        rt.begin_session_action(session_id);
        cx.notify();
        let mut params = json!({ "session_id": session_id });
        if let Some(r) = resolved {
            params["resolved"] = json!(r);
        }
        if let Some(a) = archived {
            params["archived"] = json!(a);
        }
        let (agent_id, session_id) = (agent_id.to_string(), session_id.to_string());
        cx.spawn(async move |this, cx| {
            let result = rpc.request("_querymt/session/setLifecycle", params).await;
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.runtime.get_mut(&agent_id) else {
                    return;
                };
                match result {
                    Err(err) => {
                        if let Some((r, a, known)) = previous {
                            for sess in rt.sessions_mut(&session_id) {
                                (sess.resolved, sess.archived, sess.lifecycle_known) =
                                    (r, a, known);
                                sess.open = !r && !a;
                            }
                        }
                        rt.end_session_action(
                            &session_id,
                            Some(format!("Could not update the session: {err}")),
                        );
                    }
                    Ok(_) => {
                        rt.end_session_action(&session_id, None);
                        s.schedule_sessions_refresh(&agent_id, Duration::from_millis(200), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Pending prompts of a stopped session are moot.
    fn cancel_session_requests(&mut self, session: &SessionKey, cx: &mut Context<Self>) {
        let keys: Vec<(String, bool)> = self
            .requests
            .iter()
            .filter(|r| {
                r.answerable()
                    && r.agent_id == session.agent.as_str()
                    && r.session_id.as_deref() == Some(session.session.as_str())
            })
            .map(|r| (r.key.clone(), r.is_elicitation()))
            .collect();
        for (key, elicitation) in keys {
            if elicitation {
                self.answer_elicitation(&key, "cancel", cx);
            } else {
                self.resolve_request(
                    &key,
                    json!({ "outcome": { "outcome": "cancelled" } }),
                    "Cancelled".into(),
                    false,
                    cx,
                );
            }
        }
        cx.notify();
    }

    // ---- inbox --------------------------------------------------------------

    /// Answer the live delivery of `key` and keep the card as resolved.
    fn resolve_request(
        &mut self,
        key: &str,
        result: Value,
        resolution: String,
        expect_ack: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(req) = self
            .requests
            .iter_mut()
            .find(|r| r.key == key && r.answerable())
        else {
            return;
        };
        let rpc_id = req.rpc_id.take();
        req.status = RequestStatus::Resolved(resolution);
        req.error = None;
        req.rejected = false;
        // Only a stable identity can be re-delivered to this card if the
        // agent rejects the answer.
        req.awaiting_ack = expect_ack && req.stable;
        let agent = req.agent_id.clone();
        if let (Some(id), Some(rpc)) =
            (rpc_id, self.runtime.get(&agent).and_then(|r| r.rpc.clone()))
        {
            rpc.respond(id, Ok(result));
        }
        self.trim_resolved();
        cx.notify();
    }

    /// Keep at most [`MAX_RESOLVED_REQUESTS`] answered cards (newest first).
    fn trim_resolved(&mut self) {
        let mut resolved: Vec<(f64, String)> = self
            .requests
            .iter()
            .filter(|r| !r.is_pending() && !r.awaiting_ack)
            .map(|r| (r.received_ms, r.key.clone()))
            .collect();
        if resolved.len() <= MAX_RESOLVED_REQUESTS {
            return;
        }
        resolved.sort_by(|a, b| b.0.total_cmp(&a.0));
        let drop: std::collections::HashSet<String> = resolved
            .into_iter()
            .skip(MAX_RESOLVED_REQUESTS)
            .map(|(_, k)| k)
            .collect();
        self.requests.retain(|r| !drop.contains(&r.key));
    }

    /// Requests still waiting for the user (the Inbox badge).
    pub fn pending_request_count(&self) -> usize {
        self.requests.iter().filter(|r| r.is_pending()).count()
    }

    /// A request from the agent: a new card, or the re-delivery of one already
    /// shown (reconnect, rejected answer), which keeps its card and draft.
    fn receive_request(&mut self, mut request: PendingRequest, cx: &mut Context<Self>) {
        let rpc = self
            .runtime
            .get(&request.agent_id)
            .and_then(|r| r.rpc.clone());
        let Some(ix) = self.requests.iter().position(|r| r.key == request.key) else {
            self.requests.push(request);
            cx.notify();
            return;
        };
        let existing = &mut self.requests[ix];
        if existing.answerable() {
            if existing.is_elicitation() {
                // The question is already answerable here: dismiss the duplicate.
                if let (Some(rpc), Some(id)) = (rpc, request.rpc_id.take()) {
                    rpc.respond(id, Ok(json!({ "action": "cancel" })));
                }
                return;
            }
            // A newer delivery of the same permission supersedes the old one.
            if let (Some(rpc), Some(id)) = (rpc, existing.rpc_id.take()) {
                rpc.respond(id, Ok(json!({ "outcome": { "outcome": "cancelled" } })));
            }
            existing.rpc_id = request.rpc_id.take();
        } else if existing.is_pending() || existing.awaiting_ack || existing.rejected {
            if !existing.is_pending() || (existing.awaiting_ack && !existing.rejected) {
                existing.error = Some("The agent rejected this answer.".into());
            } else if !existing.rejected {
                existing.error = None;
            }
            existing.status = RequestStatus::Pending;
            existing.rpc_id = request.rpc_id.take();
            existing.offline = false;
            existing.awaiting_ack = false;
            existing.rejected = false;
            if existing.drafts.len() != request.drafts.len() {
                existing.kind = request.kind;
                existing.drafts = request.drafts;
            }
        } else {
            // Answered for good earlier: this is a new question with the same id.
            self.requests.remove(ix);
            self.requests.push(request);
        }
        cx.notify();
    }

    /// The agent's connection is gone: no answer is sent for any card. Cards
    /// with a stable identity wait offline for a re-delivery; others retire.
    fn retire_requests(&mut self, agent_id: &str) {
        for r in self.requests.iter_mut().filter(|r| r.agent_id == agent_id) {
            r.awaiting_ack = false;
            if !r.is_pending() {
                continue;
            }
            r.rpc_id = None;
            if r.stable {
                r.offline = true;
            } else {
                r.status = RequestStatus::Resolved(RESOLVED_GONE.into());
            }
        }
    }

    /// Retire question cards of `session_id` that the agent no longer reports
    /// as pending. Only cards that existed before recovery began (`boundary`).
    fn reconcile_elicitations(
        &mut self,
        agent_id: &str,
        session_id: &str,
        pending: &[String],
        boundary: &std::collections::HashSet<String>,
    ) {
        for r in self.requests.iter_mut().filter(|r| {
            r.agent_id == agent_id
                && r.session_id.as_deref() == Some(session_id)
                && r.is_pending()
                && boundary.contains(&r.key)
        }) {
            let Some(identity) = r.identity.as_deref() else {
                continue;
            };
            if !pending.iter().any(|p| p == identity) {
                r.rpc_id = None;
                r.offline = false;
                r.status = RequestStatus::Resolved(RESOLVED_GONE.into());
            }
        }
    }

    /// `querymt/elicitation/*` notifications (and ACP `elicitation/complete`).
    fn on_elicitation_notification(&mut self, agent_id: &str, method: &str, params: &Value) {
        let method = method.trim_start_matches('_');
        if method == "querymt/elicitation/recoveryAuthority" {
            if params.get("version").and_then(Value::as_u64) == Some(ELICITATION_RECOVERY_VERSION)
                && let (Some(sid), Some(authority)) = (
                    str_at(params, "session_id").filter(|s| !s.is_empty()),
                    str_at(params, "resume_authority").filter(|s| !s.is_empty()),
                )
                && let Some(rt) = self.runtime.get_mut(agent_id)
            {
                rt.resume_authorities
                    .insert(sid.to_string(), authority.to_string());
            }
            return;
        }
        let Some(eid) = str_at(params, "elicitation_id")
            .or_else(|| str_at(params, "elicitationId"))
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let Some(req) = self
            .requests
            .iter_mut()
            .find(|r| r.agent_id == agent_id && r.identity.as_deref() == Some(eid))
        else {
            return;
        };
        match method {
            // The agent rejected the submitted answer and keeps the question
            // pending; it re-delivers it, which makes the card answerable again.
            "querymt/elicitation/validationFailed" if req.awaiting_ack => {
                req.status = RequestStatus::Pending;
                req.rpc_id = None;
                req.offline = true;
                req.awaiting_ack = false;
                req.rejected = true;
                req.error = Some(match str_at(params, "message").filter(|m| !m.is_empty()) {
                    Some(m) => format!("The agent rejected this answer: {m}"),
                    None => "The agent rejected this answer.".into(),
                });
            }
            "querymt/elicitation/completed" | "elicitation/complete" => {
                req.awaiting_ack = false;
                if req.is_pending() {
                    let outcome = match str_at(params, "outcome") {
                        Some("accept") => RESOLVED_SUBMITTED,
                        Some("decline") => "Declined",
                        Some("cancel") => "Cancelled",
                        _ if method == "elicitation/complete" => "Completed",
                        _ => RESOLVED_GONE,
                    };
                    req.rpc_id = None;
                    req.offline = false;
                    req.error = None;
                    req.status = RequestStatus::Resolved(outcome.into());
                }
                self.trim_resolved();
            }
            _ => {}
        }
    }

    /// Replace the user's answer for one field of a pending question.
    pub fn set_draft(
        &mut self,
        key: &str,
        field: usize,
        draft: FieldDraft,
        cx: &mut Context<Self>,
    ) {
        if let Some(req) = self
            .requests
            .iter_mut()
            .find(|r| r.key == key && r.is_pending())
            && let Some(slot) = req.drafts.get_mut(field)
        {
            *slot = draft;
            req.error = None;
            cx.notify();
        }
    }

    pub fn answer_permission(&mut self, key: &str, option_id: &str, cx: &mut Context<Self>) {
        let Some(resolution) =
            self.requests
                .iter()
                .find(|r| r.key == key)
                .and_then(|r| match &r.kind {
                    RequestKind::Permission { options, .. } => options
                        .iter()
                        .find(|o| o.id == option_id)
                        .map(permission_resolution),
                    RequestKind::Elicitation { .. } => None,
                })
        else {
            return;
        };
        self.resolve_request(
            key,
            json!({ "outcome": { "outcome": "selected", "optionId": option_id } }),
            resolution,
            false,
            cx,
        );
    }

    /// `action`: `accept` (with `content`), `decline` or `cancel`.
    pub fn answer_elicitation(&mut self, key: &str, action: &str, cx: &mut Context<Self>) {
        let Some(req) = self
            .requests
            .iter_mut()
            .find(|r| r.key == key && r.answerable())
        else {
            return;
        };
        let (result, resolution) = match action {
            "decline" => (json!({ "action": "decline" }), "Declined"),
            "cancel" => (json!({ "action": "cancel" }), "Cancelled"),
            "accept" => {
                let content = match &req.kind {
                    RequestKind::Elicitation { url: Some(_), .. } => Ok(None),
                    // Never submit a form whose fields cannot be represented.
                    RequestKind::Elicitation {
                        unsupported: true, ..
                    }
                    | RequestKind::Permission { .. } => return,
                    RequestKind::Elicitation { fields, .. } => {
                        elicitation_content(fields, &req.drafts).map(Some)
                    }
                };
                match content {
                    Ok(content) => {
                        let mut result = json!({ "action": "accept" });
                        if let Some(content) = content {
                            result["content"] = content;
                        }
                        (result, RESOLVED_SUBMITTED)
                    }
                    Err(message) => {
                        req.error = Some(message);
                        cx.notify();
                        return;
                    }
                }
            }
            _ => return,
        };
        self.resolve_request(key, result, resolution.into(), action == "accept", cx);
    }

    /// The listed session `session_id`: in the root catalog, else in an
    /// expanded parent's children (worktree children and forks only show
    /// up there).
    pub fn session_summary(&self, agent_id: &str, session_id: &str) -> Option<&SessionSummary> {
        let rt = self.runtime.get(agent_id)?;
        rt.sessions
            .iter()
            .chain(rt.children.values().flat_map(|c| c.sessions.iter()))
            .find(|s| s.id == session_id)
    }

    /// Only listed sessions count. Prefer the owning connection of the transcript;
    /// if more than one other connection knows the ID, do not guess.
    pub(crate) fn session_reference(&self, agent: &str, id: &str) -> Option<&SessionSummary> {
        let id = id.to_ascii_lowercase();
        if self
            .runtime
            .get(agent)
            .is_some_and(|rt| rt.delegate_references.ambiguous.contains(&id))
        {
            return None;
        }
        self.runtime
            .get(agent)
            .and_then(|rt| self.reference_on(rt, &id))
            .or_else(|| {
                let mut others = self.runtime.iter().filter_map(|(key, rt)| {
                    if key == agent {
                        None
                    } else {
                        self.reference_on(rt, &id)
                    }
                });
                let first = others.next()?;
                others.next().is_none().then_some(first)
            })
    }

    fn reference_on<'a>(&self, rt: &'a AgentRuntime, id: &str) -> Option<&'a SessionSummary> {
        if !rt.is_connected()
            || rt.delegate_references.deleted.contains(id)
            || rt.delegate_references.ambiguous.contains(id)
        {
            return None;
        }
        let mut listed = rt
            .sessions
            .iter()
            .chain(rt.children.values().flat_map(|list| &list.sessions))
            .filter(|s| s.id.eq_ignore_ascii_case(id));
        let first = listed.next();
        if let Some(first) = first {
            if listed.any(|other| {
                other.remote.as_ref().map(|r| &r.node_id)
                    != first.remote.as_ref().map(|r| &r.node_id)
            }) {
                return None;
            }
            return Some(first);
        }
        rt.delegate_references.sessions.get(id)
    }

    pub(crate) fn wants_delegate_references(&self, agent: &str, ids: &[String]) -> bool {
        use querymt_agent_session_core::reference::LOOKUP_METHOD;
        let Some(rt) = self.runtime.get(agent).filter(|rt| {
            rt.is_connected() && rt.rpc.is_some() && rt.supports_method(LOOKUP_METHOD)
        }) else {
            return false;
        };
        let cache = &rt.delegate_references;
        ids.iter().any(|id| {
            self.reference_on(rt, id).is_none()
                && !cache.wanted.contains(id)
                && !cache.deleted.contains(id)
                && cache.misses.get(id).is_none_or(|until| *until <= now_ms())
        })
    }

    /// Share a resumable metadata-only scan across rendered messages and panes.
    pub(crate) fn discover_delegate_references(
        &mut self,
        agent: &str,
        ids: &[String],
        cx: &mut Context<Self>,
    ) {
        use querymt_agent_session_core::reference::{
            LookupResponse, LookupResult, MAX_LOOKUP_IDS, ReferenceLocation,
        };
        if !self.wants_delegate_references(agent, ids) {
            return;
        }
        let wanted = ids
            .iter()
            .filter(|id| self.wants_delegate_references(agent, std::slice::from_ref(id)))
            .cloned()
            .collect::<Vec<_>>();
        let Some(rt) = self.runtime.get_mut(agent) else {
            return;
        };
        let Some(rpc) = rt.rpc.clone() else { return };
        let cache = &mut rt.delegate_references;
        cache.wanted.extend(wanted);
        if cache.running {
            return;
        }
        cache.running = true;
        let (agent, generation) = (agent.to_owned(), rt.generation);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
            while let Ok(Some(batch)) = this.update(cx, |store, _| {
                let rt = store.live(&agent, generation)?;
                let cache = &mut rt.delegate_references;
                if cache.wanted.is_empty() {
                    cache.running = false;
                    return None;
                }
                Some(
                    cache
                        .wanted
                        .iter()
                        .take(MAX_LOOKUP_IDS)
                        .cloned()
                        .collect::<Vec<_>>(),
                )
            }) {
                let result = rpc
                    .request("_querymt/session/lookup", json!({"sessionIds": batch}))
                    .await
                    .ok()
                    .and_then(|value| serde_json::from_value::<LookupResponse>(value).ok());
                let _ = this.update(cx, |store, cx| {
                    let Some(rt) = store.live(&agent, generation) else {
                        return;
                    };
                    let cache = &mut rt.delegate_references;
                    cache.misses.retain(|_, until| *until > now_ms());
                    for id in &batch {
                        if cache.wanted.remove(id) && !cache.deleted.contains(id) {
                            cache.misses.insert(id.clone(), now_ms() + 30_000.);
                        }
                    }
                    let Some(result) = result else { return };
                    for found in result.sessions {
                        let id = found.session_id;
                        if !batch.contains(&id) || cache.deleted.contains(&id) {
                            continue;
                        }
                        match found.result {
                            LookupResult::Found { metadata, .. } => {
                                let remote = match metadata.location {
                                    ReferenceLocation::Local => None,
                                    ReferenceLocation::Remote { owner } => Some(RemoteOwner {
                                        node_id: owner.node_id,
                                        label: owner.label,
                                        connected: false,
                                    }),
                                };
                                cache.sessions.insert(
                                    id.clone(),
                                    SessionSummary {
                                        agent_id: agent.clone(),
                                        id: id.clone(),
                                        cwd: metadata.cwd.unwrap_or_default(),
                                        title: metadata.title.unwrap_or_default(),
                                        fork_origin: metadata.fork_origin,
                                        remote,
                                        ..SessionSummary::default()
                                    },
                                );
                                cache.ambiguous.remove(&id);
                                cache.misses.remove(&id);
                            }
                            LookupResult::Ambiguous => {
                                cache.ambiguous.insert(id);
                            }
                            LookupResult::NotFound => {
                                cache.ambiguous.remove(&id);
                            }
                        }
                    }
                    cx.notify();
                });
            }
        });
        rt.tasks.retain(|task| !task.is_ready());
        rt.tasks.push(task);
    }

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

    /// Runtime of `id` if `generation` is still the current connection.
    pub(crate) fn known_reference_pin(&self, summary: &SessionSummary) -> Option<bool> {
        // Mesh pins live on the owning node, not in the viewer's catalog.
        if summary.remote.is_some() || !self.runtime.get(&summary.agent_id)?.can_pin() {
            return None;
        }
        self.session_summary(&summary.agent_id, &summary.id)
            .map(|listed| listed.pinned)
    }

    pub(crate) fn reference_glance_stamp(&self, summary: &SessionSummary) -> Option<(u64, u64)> {
        let rt = self.runtime.get(&summary.agent_id)?;
        rt.is_connected().then(|| {
            (
                rt.generation,
                rt.delegate_references
                    .glance_revisions
                    .get(&summary.id)
                    .copied()
                    .unwrap_or_default(),
            )
        })
    }

    pub(crate) fn load_reference_glance(
        &mut self,
        summary: &SessionSummary,
        cx: &mut Context<Self>,
    ) -> Option<
        futures::channel::oneshot::Receiver<
            Option<querymt_agent_session_core::reference::SessionGlance>,
        >,
    > {
        use futures::future::{Either, select};
        use querymt_agent_session_core::reference::{
            LOOKUP_METHOD, LookupResponse, LookupResult, ReferenceLocation, SessionGlance,
        };
        let rt = self.runtime.get_mut(&summary.agent_id)?;
        if !rt.is_connected() || !rt.supports_method(LOOKUP_METHOD) {
            return None;
        }
        let rpc = rt.rpc.clone()?;
        let (send, receive) = futures::channel::oneshot::channel();
        let references = &mut rt.delegate_references;
        let remote = summary.remote.as_ref().map(|r| r.node_id.clone());
        let id = summary.id.clone();
        if remote.is_none()
            && let Some((at, glance)) = references.glances.get(&id)
            && now_ms() - at < 30_000.
        {
            let _ = send.send(Some(glance.clone()));
            return Some(receive);
        }
        // Never join an authorization check from an earlier remote hover.
        if !references.glance_in_flight.insert(id.clone()) {
            return None;
        }
        let (agent, generation, revision) = (
            summary.agent_id.clone(),
            rt.generation,
            *references.glance_revisions.entry(id.clone()).or_default(),
        );
        cx.spawn(async move |store, cx| {
            let request = rpc.request(
                "_querymt/session/lookup",
                json!({"sessionIds": [&id], "includeLastTurn": true}),
            );
            let deadline = cx.background_executor().timer(Duration::from_secs(2));
            let glance = match select(Box::pin(request), Box::pin(deadline)).await {
                Either::Left((Ok(value), _)) => serde_json::from_value::<LookupResponse>(value)
                    .ok()
                    .and_then(|res| {
                        let entry = res
                            .sessions
                            .into_iter()
                            .find(|e| e.session_id.eq_ignore_ascii_case(&id))?;
                        let LookupResult::Found {
                            metadata,
                            last_turn,
                            glance_status,
                        } = entry.result
                        else {
                            return None;
                        };
                        let matches_owner = match metadata.location {
                            ReferenceLocation::Local => remote.is_none(),
                            ReferenceLocation::Remote { owner } => {
                                remote.as_deref() == Some(owner.node_id.as_str())
                            }
                        };
                        matches_owner.then_some(SessionGlance {
                            status: glance_status.map(|status| *status).unwrap_or_default(),
                            last_turn: last_turn.flatten(),
                        })
                    }),
                _ => None,
            };
            let glance = store
                .update(cx, |store, _| {
                    let rt = store.live(&agent, generation)?;
                    let cache = &mut rt.delegate_references;
                    cache.glance_in_flight.remove(&id);
                    let glance = glance.filter(|_| {
                        cache.glance_revisions.get(&id) == Some(&revision)
                            && !cache.deleted.contains(&id.to_ascii_lowercase())
                    })?;
                    if remote.is_none() {
                        cache.glances.retain(|_, (at, _)| now_ms() - *at < 30_000.);
                        if cache.glances.len() < 64 {
                            cache.glances.insert(id, (now_ms(), glance.clone()));
                        }
                    }
                    Some(glance)
                })
                .ok()
                .flatten();
            let _ = send.send(glance);
        })
        .detach();
        Some(receive)
    }

    fn invalidate_reference_glance(&mut self, key: &SessionKey) {
        if let Some(rt) = self.runtime.get_mut(key.agent.as_str()) {
            let cache = &mut rt.delegate_references;
            cache.glances.remove(key.session.as_str());
            if let Some(revision) = cache.glance_revisions.get_mut(key.session.as_str()) {
                *revision = revision.wrapping_add(1);
            }
        }
    }

    fn live(&mut self, id: &str, generation: u64) -> Option<&mut AgentRuntime> {
        self.runtime
            .get_mut(id)
            .filter(|rt| rt.generation == generation)
    }

    fn fail(&mut self, id: &str, generation: u64, reason: String, cx: &mut Context<Self>) {
        let Some(rt) = self.live(id, generation) else {
            return;
        };
        if let Some(rpc) = rt.rpc.take() {
            rpc.close();
        }
        rt.log_error(format!("Error: {reason}"));
        rt.state = ConnState::Failed(reason);
        rt.busy = false;
        self.retire_requests(id);
        self.rebind_sessions(id, false, cx);
        self.schedule_reconnect(id, generation, cx);
        cx.notify();
    }

    /// Like the web client: a WebSocket agent that is set to start
    /// automatically retries after a dropped or failed connection, backing
    /// off from 250 ms to 8 s. A manual connect or disconnect bumps the
    /// generation, which cancels the pending retry.
    fn schedule_reconnect(&mut self, id: &str, generation: u64, cx: &mut Context<Self>) {
        let Some(config) = self.config(id) else {
            return;
        };
        if !config.is_websocket() || !config.auto_start {
            return;
        }
        let Some(rt) = self.live(id, generation) else {
            return;
        };
        let delay = reconnect_delay(rt.reconnect_attempt);
        rt.reconnect_attempt += 1;
        rt.log_warn(format!(
            "Reconnecting in {:.1}s (attempt {})…",
            delay.as_secs_f32(),
            rt.reconnect_attempt
        ));
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |s, cx| {
                let waiting = s
                    .live(&id, generation)
                    .is_some_and(|rt| matches!(rt.state, ConnState::Failed(_)));
                if waiting {
                    s.connect(&id, cx);
                }
            });
        })
        .detach();
    }

    fn on_incoming(
        &mut self,
        id: &str,
        generation: u64,
        incoming: Incoming,
        cx: &mut Context<Self>,
    ) {
        match incoming {
            Incoming::Request {
                id: request_id,
                method,
                params,
            } => {
                let Some(rpc) = self.live(id, generation).and_then(|rt| rt.rpc.clone()) else {
                    return;
                };
                match parse_request(id, request_id.clone(), &method, &params) {
                    Some(request) => self.receive_request(request, cx),
                    None => rpc.respond(
                        request_id,
                        Err((
                            -32601,
                            format!("Method not supported by this client: {method}"),
                        )),
                    ),
                }
            }
            Incoming::Notification { method, params } => {
                // The open session an input is addressed to; inputs for a
                // session no surface holds change no transcript.
                let key = SessionKey::from_update(id, &params);
                if let Some(key) = &key
                    && (method.ends_with("session/stateUpdate")
                        || method.ends_with("session/runtimeChanged")
                        || method.ends_with("session/plansChanged")
                        || method.contains("lifecycle")
                        || params
                            .pointer("/update/sessionUpdate")
                            .and_then(Value::as_str)
                            == Some("agent_message_chunk"))
                {
                    self.invalidate_reference_glance(key);
                }
                if method == "session/update"
                    && let Some(key) = &key
                    && self.live(id, generation).is_some()
                    && self.project_title_notification(key, &params, cx)
                {
                    return;
                }
                let target = key.as_ref().and_then(|k| self.live_session(k));
                if method == "session/update" {
                    match &target {
                        Some(session) => session.update(cx, |o, cx| {
                            o.view.queue_session_update(&params);
                            o.schedule_flush(cx);
                        }),
                        // No surface holds it yet (e.g. `launch` before its
                        // view exists): keep what it advertises.
                        None => self.note_early_commands(id, &params),
                    }
                }
                // Run state of any run, including ones other clients started.
                // Child links arrive as `subagent_update`s through the core.
                if method
                    .trim_start_matches('_')
                    .ends_with("session/stateUpdate")
                    && let Some(session) = &target
                {
                    session.update(cx, |o, cx| {
                        o.view.queue_state_update(&params);
                        o.schedule_flush(cx);
                    });
                }
                if method.ends_with("session/runtimeChanged") {
                    let sid = params
                        .get("session_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let phase = params
                        .pointer("/runtime/phase")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if let Some(session) = &target {
                        session.update(cx, |o, cx| {
                            if let Some(rt) = params.get("runtime") {
                                o.view.queue_runtime(rt);
                            }
                            o.schedule_flush(cx);
                        });
                    }
                    if let Some(s) = self
                        .runtime
                        .get_mut(id)
                        .and_then(|rt| rt.sessions.iter_mut().find(|s| s.id == sid))
                    {
                        s.phase = phase;
                    }
                    cx.notify();
                }
                if method.ends_with("session/inputState")
                    && let Some(session) = &target
                {
                    let input_id = params
                        .get("input_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let delivery = params
                        .get("delivery")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let state = params
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    // The core lists the input for any client; an input
                    // sent from here waits for its submit response to
                    // learn its agent id, so an early state is kept.
                    session.update(cx, |o, cx| {
                        o.view.queue_input_state(&params);
                        o.view.note_input_state(&input_id, &delivery, &state);
                        o.schedule_flush(cx);
                    });
                }
                if method
                    .trim_start_matches('_')
                    .starts_with("querymt/elicitation/")
                    || method == "elicitation/complete"
                {
                    self.on_elicitation_notification(id, &method, &params);
                    cx.notify();
                }
                // Plans of listed sessions are patched in place; no re-list.
                if method.trim_start_matches('_') == "querymt/session/plansChanged" {
                    self.on_plans_changed(id, &params, cx);
                }
                if method.contains("runtimeChanged")
                    || method.contains("lifecycle")
                    || method.ends_with("session/update")
                {
                    self.schedule_sessions_refresh(id, Duration::from_millis(1200), cx);
                } else if method.trim_start_matches('_') == "querymt/session/pinsChanged" {
                    if let Some(key) = &key {
                        self.invalidate_reference_glance(key);
                    }
                    self.on_pins_changed(id, &params, cx);
                } else if mesh_live::is_membership_change(&method) {
                    self.on_mesh_membership_changed(id, cx);
                } else if method.trim_start_matches('_') == mesh_access::CHANGED {
                    self.on_peer_access_changed(id, &params, cx);
                } else if method.trim_start_matches('_') == "querymt/session/toolsChanged" {
                    self.on_tools_changed(id, &params, cx);
                } else if method.trim_start_matches('_') == "querymt/session/mcpAuthRequired" {
                    self.on_mcp_auth_required(id, &params, cx);
                } else if plugins::is_plugin_update(&method) {
                    self.on_plugin_update(id, &method, &params, cx);
                } else if method.trim_start_matches('_') == "querymt/schedules/changed" {
                    if self
                        .live(id, generation)
                        .is_some_and(|rt| rt.schedules.loaded || rt.schedules.loading)
                    {
                        self.refresh_schedules(id, cx);
                    }
                } else if method.ends_with("session/delegateModelsChanged") {
                    if let Some(key) = key.as_ref().filter(|_| target.is_some()) {
                        self.refresh_delegates(key, cx);
                    }
                } else if method.trim_start_matches('_') == recipes::PROGRESS {
                    self.on_recipe_progress(id, &params, cx);
                } else if method.contains("models/changed") {
                    // The agent rebuilt its catalog (credentials, plugins, mesh).
                    self.reload_models(id, cx);
                } else if method.contains("nodesChanged") {
                    self.refresh(id, cx);
                }
            }
        }
    }

    /// Debounced `session/list` refresh after runtime notifications.
    fn schedule_sessions_refresh(&mut self, id: &str, delay: Duration, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(id) else {
            return;
        };
        let Some(rpc) = rt.rpc.clone() else { return };
        if rt.refresh_scheduled {
            return;
        }
        rt.refresh_scheduled = true;
        let (generation, id) = (rt.generation, id.to_string());
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            // The first page holds everything that changed recently; merge it in.
            let remote_nodes = this
                .read_with(cx, |s, _| s.prefs.remote_node_ids())
                .unwrap_or_default();
            let scope = root_scope(&remote_nodes);
            let sessions = titles::read_catalog(&this, &id, generation, cx, || {
                fetch_session_page(&rpc, &id, Some(&scope), None)
            })
            .await
            .map(|(page, _)| page);
            let _ = this.update(cx, |s, cx| {
                let Some(rt) = s.live(&id, generation) else {
                    return;
                };
                rt.refresh_scheduled = false;
                match sessions {
                    Ok(fresh) => {
                        merge_sessions(rt, fresh);
                        rt.sessions_loaded = true;
                        rt.sessions_error = None;
                    }
                    Err(err) => rt.sessions_error = Some(err),
                }
                cx.notify();
            });
        });
        rt.tasks.push(task);
        rt.tasks.retain(|t| !t.is_ready());
    }
}

/// Safety cap on `session/list` pages for the full catalog (250 per page):
/// the whole history is loaded so tab counts and search are complete.
const CATALOG_PAGES: usize = 200;
/// Children pages of one parent (10 per page).
const CHILD_PAGES: usize = 50;

#[derive(Default)]
struct DelegateReferences {
    sessions: HashMap<String, SessionSummary>,
    wanted: std::collections::HashSet<String>,
    deleted: std::collections::HashSet<String>,
    ambiguous: std::collections::HashSet<String>,
    misses: HashMap<String, f64>,
    glances: HashMap<String, (f64, querymt_agent_session_core::reference::SessionGlance)>,
    glance_revisions: HashMap<String, u64>,
    glance_in_flight: std::collections::HashSet<String>,
    running: bool,
}

/// `session/list` scope of the catalog: root sessions only, as the desktop
/// app lists (`DEFAULT_SESSION_LIST_SCOPE`). Forks load per parent.
fn root_scope(remote_nodes: &[String]) -> Value {
    let mut meta = json!({ "session_scope": "root" });
    // Mesh peers whose sessions are listed too (desktop `remoteNodeIds`).
    if !remote_nodes.is_empty() {
        meta["remoteNodeIds"] = json!(remote_nodes);
    }
    meta
}

/// Merge listed sessions into `rt`, newest first; listed entries replace
/// the known ones of the same id.
fn merge_sessions(rt: &mut AgentRuntime, listed: Vec<SessionSummary>) {
    let ids: std::collections::HashSet<String> = listed.iter().map(|s| s.id.clone()).collect();
    let mut merged = listed;
    merged.extend(rt.sessions.drain(..).filter(|s| !ids.contains(&s.id)));
    merged.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    rt.sessions = merged;
}

/// Follow `session/list` cursors up to `max_pages`, with optional `_meta`.
async fn fetch_session_pages(
    rpc: &RpcClient,
    agent_id: &str,
    meta: Option<Value>,
    max_pages: usize,
) -> Result<Vec<SessionSummary>, String> {
    let mut sessions = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..max_pages {
        let (page, next) =
            fetch_session_page(rpc, agent_id, meta.as_ref(), cursor.as_deref()).await?;
        sessions.extend(page);
        // A repeated cursor would loop forever; stop instead.
        if next.is_none() || next == cursor {
            break;
        }
        cursor = next;
    }
    Ok(sessions)
}

/// One `session/list` page and the cursor of the next, if any.
async fn fetch_session_page(
    rpc: &RpcClient,
    agent_id: &str,
    meta: Option<&Value>,
    cursor: Option<&str>,
) -> Result<(Vec<SessionSummary>, Option<String>), String> {
    let mut params = match cursor {
        Some(c) => json!({ "cursor": c }),
        None => json!({}),
    };
    if let Some(meta) = meta {
        params["_meta"] = meta.clone();
    }
    let page = rpc
        .request("session/list", params)
        .instrument(tracing::info_span!(
            "sessions.page",
            page.cursor = cursor.is_some()
        ))
        .await?;
    let sessions = page
        .get("sessions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|s| SessionSummary::from_list_entry(agent_id, s))
        .filter(|s| !s.id.is_empty())
        .collect();
    let next = page
        .get("nextCursor")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
        .map(str::to_owned);
    Ok((sessions, next))
}

/// After a (re)connect, re-attach the questions still pending for sessions
/// whose resume authority this app holds (desktop `recoverPendingElicitations`).
/// The agent re-delivers them, which rebinds the offline cards; cards it no
/// longer reports are retired without sending any answer.
async fn recover_elicitations(
    this: &WeakEntity<AgentsStore>,
    id: &str,
    generation: u64,
    rpc: &RpcClient,
    cx: &mut AsyncApp,
) {
    let Ok(Some((authorities, boundary))) = this.update(cx, |s, _| {
        let endpoint_ok = s
            .config(id)
            .is_some_and(|c| recovery_transport_ok(&c.endpoint));
        let rt = s.runtime.get(id).filter(|rt| rt.generation == generation)?;
        if !endpoint_ok || rt.resume_authorities.is_empty() {
            return None;
        }
        let boundary: std::collections::HashSet<String> = s
            .requests
            .iter()
            .filter(|r| r.agent_id == id)
            .map(|r| r.key.clone())
            .collect();
        Some((rt.resume_authorities.clone(), boundary))
    }) else {
        return;
    };
    let version = ELICITATION_RECOVERY_VERSION;
    for (session_id, authority) in authorities {
        let listed = rpc
            .request_detailed(
                "_querymt/elicitation/listPendingSessions",
                json!({ "version": version, "resume_authority": authority }),
            )
            .await;
        let session_ids: Vec<String> = match listed {
            Ok(v) => v
                .get("session_ids")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect(),
            Err(err) => {
                let denied = err
                    .raw()
                    .and_then(|r| r.get("code"))
                    .and_then(Value::as_i64)
                    == Some(ELICITATION_RECOVERY_DENIED);
                if denied {
                    // Expired or revoked: forget it; its questions are gone.
                    let _ = this.update(cx, |s, cx| {
                        if let Some(rt) = s.live(id, generation) {
                            rt.resume_authorities.remove(&session_id);
                        }
                        s.reconcile_elicitations(id, &session_id, &[], &boundary);
                        cx.notify();
                    });
                }
                continue;
            }
        };
        for attached in &session_ids {
            let Ok(v) = rpc
                .request(
                    "_querymt/elicitation/attachSession",
                    json!({
                        "version": version,
                        "session_id": attached,
                        "resume_authority": authority,
                    }),
                )
                .await
            else {
                // Keep offline cards for a later reconnect.
                continue;
            };
            let pending: Vec<String> = v
                .get("elicitation_ids")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect();
            let _ = this.update(cx, |s, cx| {
                s.reconcile_elicitations(id, attached, &pending, &boundary);
                cx.notify();
            });
        }
        if !session_ids.contains(&session_id) {
            let _ = this.update(cx, |s, cx| {
                s.reconcile_elicitations(id, &session_id, &[], &boundary);
                cx.notify();
            });
        }
    }
}

/// Capabilities, models, sessions, mesh — each applied as soon as it arrives.
async fn load_details(
    this: WeakEntity<AgentsStore>,
    id: String,
    generation: u64,
    rpc: Rc<RpcClient>,
    cx: &mut AsyncApp,
) {
    macro_rules! apply {
        ($f:expr) => {
            if this
                .update(cx, |s, cx| {
                    if let Some(rt) = s.live(&id, generation) {
                        #[allow(clippy::redundant_closure_call)]
                        ($f)(rt);
                        cx.notify();
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false)
                == false
            {
                return;
            }
        };
    }

    let caps = rpc
        .request("_querymt/capabilities", json!({}))
        .instrument(tracing::info_span!("agent.capabilities"))
        .await;
    let has_mesh = caps
        .as_ref()
        .ok()
        .and_then(|c| c.pointer("/features/mesh"))
        .and_then(Value::as_bool)
        == Some(true);
    let recovery = caps.as_ref().is_ok_and(supports_elicitation_recovery);
    let caps_error = caps.as_ref().err().map(ToString::to_string);
    apply!(|rt: &mut AgentRuntime| match caps {
        Ok(caps) => rt.capabilities = Some(caps),
        Err(err) => rt.log_warn(format!("Capabilities unavailable: {err}")),
    });
    let _ = this.update(cx, |s, cx| {
        // What the agent can do is known now: open sessions use it.
        s.rebind_sessions(&id, false, cx);
        // So can a join that waited for this restart (or a link for an
        // agent): it needs nothing of the models and sessions read below.
        s.join_after_connect(&id, caps_error, cx);
    });
    if recovery {
        recover_elicitations(&this, &id, generation, &rpc, cx)
            .instrument(tracing::info_span!("agent.recover_elicitations"))
            .await;
    }

    // Pending until hydrated: a `models/changed` meanwhile is read after it,
    // and a later read's answer is not replaced by this one.
    let Ok(Some(read)) = this.update(cx, |s, cx| {
        let read = s.live(&id, generation).map(AgentRuntime::begin_models_read);
        cx.notify();
        read
    }) else {
        return;
    };
    let models = fetch_models(&rpc, ModelsRead::Current)
        .instrument(tracing::info_span!("agent.models"))
        .await;
    let parsed = models.as_ref().ok().cloned();
    apply!(|rt: &mut AgentRuntime| {
        rt.models_loaded = true;
        match models {
            Ok(models) => rt.apply_models_read(read, models),
            Err(err) => rt.log_warn(format!("Models unavailable: {err}")),
        }
    });
    // Capabilities (context window, modalities) come from a second call; apply
    // them once they arrive so the list is usable immediately.
    if let Some(models) = parsed.filter(|m| !m.models.is_empty()) {
        let models = models
            .hydrated(&rpc)
            .instrument(tracing::info_span!("agent.model_info"))
            .await;
        apply!(|rt: &mut AgentRuntime| rt.apply_models_read(read, models));
    }
    apply!(|rt: &mut AgentRuntime| rt.end_models_read(read));
    let _ = this.update(cx, |s, cx| s.after_models_read(&id, generation, cx));

    // The whole catalog, so lifecycle tab counts and search cover every session.
    let catalog_span = tracing::info_span!(
        "sessions.catalog",
        sessions.count = tracing::field::Empty,
        sessions.apply_ms = tracing::field::Empty,
    );
    // The first page (most recent sessions) is shown at once: the sidebar,
    // the Sessions page and deep links need only it. Paging the whole catalog
    // took ~15s for ~6k sessions and blocked all of them until it finished.
    let remote_nodes = this
        .read_with(cx, |s, _| s.prefs.remote_node_ids())
        .unwrap_or_default();
    let scope = root_scope(&remote_nodes);
    let first = titles::read_catalog(&this, &id, generation, cx, || {
        fetch_session_page(&rpc, &id, Some(&scope), None)
    })
    .instrument(catalog_span.clone())
    .await;
    let next = first.as_ref().ok().and_then(|(_, next)| next.clone());
    let apply_started = now_ms();
    apply!(|rt: &mut AgentRuntime| match first {
        Ok((sessions, _)) => {
            rt.sessions = sessions;
            rt.sessions_loaded = true;
            rt.catalog_loading = next.is_some();
            rt.sessions_error = None;
            // Expanded children reload on next expansion.
            rt.children.clear();
        }
        Err(err) => {
            rt.log_warn(format!("Sessions unavailable: {err}"));
            rt.sessions_loaded = true;
            rt.catalog_loading = false;
            rt.sessions_error = Some(err);
        }
    });
    catalog_span.record("sessions.apply_ms", now_ms() - apply_started);

    // The rest of the catalog (tab counts, search) loads alongside the
    // extras, each page shown as it arrives (as the desktop app does).
    let rest = {
        let (rpc, id, span) = (rpc.clone(), id.clone(), catalog_span.clone());
        let (this, mut cx2) = (this.clone(), cx.clone());
        async move {
            let Some(cursor) = next else {
                return Ok(());
            };
            let mut cursor = Some(cursor);
            for _ in 1..CATALOG_PAGES {
                let Some(current) = cursor.take() else { break };
                // The agent answers a `session/load` far slower while catalog
                // pages are in flight (6.1s instead of 0.3s): let an open
                // session load first.
                while this
                    .read_with(&cx2, |s, cx| s.any_session_loading(cx))
                    .unwrap_or(false)
                {
                    cx2.background_executor()
                        .timer(Duration::from_millis(50))
                        .await;
                }
                let (page, next) = titles::read_catalog(&this, &id, generation, &cx2, || {
                    fetch_session_page(&rpc, &id, Some(&scope), Some(&current))
                })
                .await?;
                let live = this
                    .update(&mut cx2, |s, cx| {
                        let Some(rt) = s.live(&id, generation) else {
                            return false;
                        };
                        // Entries listed meanwhile (a refresh) are newer: keep them.
                        let known: std::collections::HashSet<&str> =
                            rt.sessions.iter().map(|s| s.id.as_str()).collect();
                        let older: Vec<SessionSummary> = page
                            .into_iter()
                            .filter(|s| !known.contains(s.id.as_str()))
                            .collect();
                        merge_sessions(rt, older);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !live {
                    return Ok(());
                }
                // A repeated cursor would loop forever; stop instead.
                cursor = next.filter(|n| *n != current);
            }
            Ok::<_, String>(())
        }
        .instrument(span)
    };
    let extras = load_extras(
        this.clone(),
        id.clone(),
        generation,
        rpc.clone(),
        has_mesh,
        cx,
    )
    .instrument(tracing::info_span!("agent.extras"));
    let (rest, ()) = futures::join!(rest, extras);
    apply!(|rt: &mut AgentRuntime| {
        rt.catalog_loading = false;
        if let Err(err) = rest {
            rt.log_warn(format!("Older sessions unavailable: {err}"));
        }
    });
    // Separate from the extras: one provider may take seconds to answer.
    let _ = this.update(cx, |s, cx| s.load_accounts(&id, false, cx));
    if let Ok(Some(count)) =
        this.read_with(cx, |s, _| s.runtime.get(&id).map(|rt| rt.sessions.len()))
    {
        catalog_span.record("sessions.count", count);
    }
    drop(catalog_span);
    apply!(|rt: &mut AgentRuntime| {
        rt.busy = false;
        let summary = format!(
            "Loaded control API v{}, {} models, {} sessions",
            rt.control_version().map_or("?".into(), |v| v.to_string()),
            rt.models.len(),
            rt.sessions.len()
        );
        rt.log(summary);
    });
}

/// Which catalog [`fetch_models`] reads.
#[derive(Clone, Copy, Debug)]
enum ModelsRead {
    /// The agent's current catalog (`_querymt/models`).
    Current,
    /// A rebuilt catalog: `_querymt/refreshModels` answers once the rebuild
    /// completed (agents that ignore `wait_for_completion` answer at once and
    /// announce the rebuilt catalog with `models/changed`).
    Rebuild,
}

/// The models of a `_querymt/models` or `refreshModels` answer and the
/// providers whose listing failed.
#[derive(Clone, Debug, Default)]
struct ModelsAnswer {
    models: Vec<Model>,
    errors: std::collections::BTreeMap<String, String>,
}

impl ModelsAnswer {
    fn parse(v: &Value) -> Self {
        Self {
            models: parse_models(v),
            errors: parse_provider_errors(v),
        }
    }

    async fn hydrated(self, rpc: &RpcClient) -> Self {
        if self.models.is_empty() {
            return self;
        }
        Self {
            models: hydrate_model_info(rpc, self.models).await,
            errors: self.errors,
        }
    }
}

async fn fetch_models(rpc: &RpcClient, read: ModelsRead) -> Result<ModelsAnswer, String> {
    let answer = match read {
        ModelsRead::Current => rpc.request("_querymt/models", json!({})).await,
        ModelsRead::Rebuild => {
            rpc.request(
                "_querymt/refreshModels",
                json!({ "wait_for_completion": true }),
            )
            .await
        }
    };
    answer.map(|v| ModelsAnswer::parse(&v))
}

/// `meta.provider_errors` of a models answer: provider -> error.
fn parse_provider_errors(v: &Value) -> std::collections::BTreeMap<String, String> {
    v.pointer("/meta/provider_errors")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(provider, error)| Some((provider.clone(), error.as_str()?.to_owned())))
        .collect()
}

/// Models of a `_querymt/models` (or `refreshModels`) response.
fn parse_models(v: &Value) -> Vec<Model> {
    v.get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let s = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_owned);
            let id = s("id")?;
            let model =
                s("model").unwrap_or_else(|| id.rsplit('/').next().unwrap_or(&id).to_string());
            Some(Model {
                label: s("label").unwrap_or_else(|| model.clone()),
                provider: s("provider").unwrap_or_default(),
                model,
                node: s("node_label")
                    .filter(|l| !l.trim().is_empty())
                    .or_else(|| s("node_id").map(|n| crate::util::short_peer(&n))),
                node_id: s("node_id"),
                context: None,
                modalities: Vec::new(),
                raw: m.clone(),
                id,
            })
        })
        .collect()
}

/// Fill `context` and `modalities` from `_querymt/modelInfo`; models stay as they are on failure.
async fn hydrate_model_info(rpc: &RpcClient, mut models: Vec<Model>) -> Vec<Model> {
    let mut seen = std::collections::HashSet::new();
    let identities: Vec<Value> = models
        .iter()
        .filter(|m| seen.insert(format!("{}/{}", m.provider, m.model)))
        .map(|m| json!({ "provider": m.provider, "model": m.model }))
        .collect();
    let Ok(resp) = rpc
        .request("_querymt/modelInfo", json!({ "models": identities }))
        .await
    else {
        return models;
    };
    let Some(infos) = resp.get("models").and_then(Value::as_object) else {
        return models;
    };
    for m in &mut models {
        let Some(info) = infos
            .get(&format!("{}/{}", m.provider, m.model))
            .filter(|i| !i.is_null())
        else {
            continue;
        };
        // The wire shape is flat (`limit`, `modalities`) but older agents nest it.
        m.context = info
            .pointer("/limit/context")
            .or_else(|| info.pointer("/limits/context"))
            .and_then(Value::as_u64);
        let input = info
            .pointer("/modalities/input")
            .or_else(|| info.pointer("/capabilities/modalities/input"));
        m.modalities = input
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        m.modalities.dedup();
    }
    models
}

// ---------------------------------------------------------------------------
// Session config helpers

fn config_options(response: &Value) -> Vec<Value> {
    response
        .get("configOptions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Delay before automatic reconnect attempt `attempt` (0-based): doubling
/// from 250 ms, capped at 8 s, as the web client does.
fn reconnect_delay(attempt: u32) -> std::time::Duration {
    let ms = (250u64 << attempt.min(5)).min(8_000);
    std::time::Duration::from_millis(ms)
}

fn update_options(options: &mut Vec<Value>, response: &Value) {
    let fresh = config_options(response);
    if !fresh.is_empty() {
        *options = fresh;
    }
}

/// Record a successful `set_config_option`: the agent's fresh option list
/// when it sends one, otherwise the chosen value on the option itself.
fn apply_option_value(options: &mut Vec<Value>, response: &Value, id: &str, value: &str) {
    if !config_options(response).is_empty() {
        update_options(options, response);
    } else if let Some(o) = options
        .iter_mut()
        .find(|o| o.get("id").and_then(Value::as_str) == Some(id))
    {
        o["currentValue"] = Value::String(value.to_string());
    }
}

/// Find a select config option by id/category/name alias; returns its id and choice values.
fn find_option(options: &[Value], aliases: &[&str]) -> Option<(String, Vec<String>)> {
    let norm = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .map(|s| s.to_lowercase().replace(['-', ' '], "_"))
    };
    let option = options.iter().find(|o| {
        ["id", "category", "name"]
            .iter()
            .filter_map(|k| norm(o.get(*k)))
            .any(|v| aliases.contains(&v.as_str()))
    })?;
    let id = option.get("id")?.as_str()?.to_string();
    let mut values = Vec::new();
    for entry in option
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match entry.get("options").and_then(Value::as_array) {
            Some(group) => values.extend(
                group
                    .iter()
                    .filter_map(|e| e.get("value")?.as_str().map(str::to_owned)),
            ),
            None => values.extend(
                entry
                    .get("value")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            ),
        }
    }
    Some((id, values))
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Copyable report for a failed `session/load`: what was asked, of whom, and
/// the agent's raw JSON-RPC error (its `data` usually carries the real cause).
pub(crate) fn load_error_report(
    agent: &str,
    params: &Value,
    err: &crate::rpc::RpcError,
    elapsed_ms: f64,
) -> String {
    let pretty = |v: &Value| serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string());
    let raw = err.raw().map_or_else(
        || "(none: the request failed before the agent answered)".to_string(),
        pretty,
    );
    format!(
        "QueryMT GPUI {version} · session/load failed\n\
         Session: {session}\n\
         Workspace: {cwd}\n\
         Agent: {agent}\n\
         Time: {time} ({elapsed:.0} ms)\n\
         Error: {err}\n\n\
         Agent error (JSON-RPC):\n{raw}\n\n\
         Request params:\n{params}\n",
        version = crate::util::APP_VERSION,
        session = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("?"),
        cwd = params.get("cwd").and_then(Value::as_str).unwrap_or("?"),
        time = crate::util::rfc3339_now(),
        elapsed = elapsed_ms,
        params = pretty(params),
    )
}

/// ACP prompt blocks: text plus attachments. Images are native `image` blocks
/// unless `image_mode` asks for resources; other files are always embedded resources.
/// Serialized size of a value, counted without building the string.
pub(crate) fn json_size(value: &Value) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

pub(crate) fn prompt_content(
    prompt: &str,
    attachments: &[Attachment],
    image_mode: ImageSendMode,
) -> Vec<Value> {
    let mut content = Vec::new();
    if !prompt.is_empty() {
        content.push(json!({ "type": "text", "text": prompt }));
    }
    for a in attachments {
        let meta =
            json!({ "querymt": { "attachment_id": a.id, "filename": a.name, "size": a.size } });
        if a.is_image() && image_mode == ImageSendMode::Image {
            content.push(
                json!({ "type": "image", "data": a.data, "mimeType": a.mime, "_meta": meta }),
            );
        } else {
            content.push(json!({
                "type": "resource",
                "_meta": meta,
                "resource": {
                    "uri": format!("attachment:///{}/{}", percent_encode(&a.id), percent_encode(&a.name)),
                    "blob": a.data,
                    "mimeType": a.mime,
                    "_meta": meta,
                },
            }));
        }
    }
    content
}

fn strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_owned))
        .collect()
}

/// Mesh status/nodes/invites, provider auth and profiles; each applied as it arrives.
async fn load_extras(
    this: WeakEntity<AgentsStore>,
    id: String,
    generation: u64,
    rpc: Rc<RpcClient>,
    has_mesh: bool,
    cx: &mut AsyncApp,
) {
    let apply = |f: Box<dyn FnOnce(&mut AgentRuntime)>, cx: &mut AsyncApp| -> bool {
        this.update(cx, |s, cx| {
            let Some(rt) = s.live(&id, generation) else {
                return false;
            };
            f(rt);
            cx.notify();
            true
        })
        .unwrap_or(false)
    };
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);

    if has_mesh {
        let status = rpc.request("_querymt/mesh/status", json!({})).await;
        let ok = apply(
            Box::new(move |rt| {
                if let Ok(m) = status {
                    let relays = m
                        .pointer("/iroh/relays")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .map(|r| {
                            (
                                r.get("url")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                                r.get("connected").and_then(Value::as_bool).unwrap_or(false),
                            )
                        })
                        .collect();
                    rt.mesh = Some(MeshStatus {
                        enabled: m.get("enabled").and_then(Value::as_bool).unwrap_or(false),
                        peer_id: m.get("peer_id").and_then(Value::as_str).map(str::to_owned),
                        hostname: m.get("hostname").and_then(Value::as_str).map(str::to_owned),
                        peers: m
                            .get("known_peer_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                        transport: m
                            .get("transport")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        relays,
                        scopes: m
                            .get("scopes")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|s| {
                                Some(MeshScope {
                                    kind: text(s, "kind")?,
                                    id: text(s, "id")?,
                                    name: text(s, "name").or_else(|| text(s, "mesh_name")),
                                    role: text(s, "role"),
                                })
                            })
                            .collect(),
                    });
                }
            }),
            cx,
        );
        if !ok {
            return;
        }
        let nodes = rpc.request("_querymt/mesh/nodes", json!({})).await;
        let invites = rpc.request("_querymt/mesh/listInvites", json!({})).await;
        if !apply(
            Box::new(move |rt| {
                if let Ok(v) = nodes {
                    rt.mesh_nodes = v
                        .get("nodes")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|n| {
                            Some(MeshNode {
                                id: text(n, "id")?,
                                label: text(n, "label").unwrap_or_default(),
                                active_sessions: n
                                    .get("active_sessions")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0),
                                capabilities: strs(n.get("capabilities")),
                                transport: text(n, "transport").unwrap_or_default(),
                            })
                        })
                        .collect();
                    rt.mesh_nodes.sort_by_key(|a| a.label.to_lowercase());
                    rt.remember_peer_labels();
                    rt.name_model_nodes();
                    rt.managed_peers = mesh_access::managed_peers(&v);
                }
                if let Ok(v) = invites {
                    let num = |i: &Value, k: &str| i.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                    rt.mesh_invites = v
                        .get("invites")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|i| {
                            Some(MeshInvite {
                                id: text(i, "invite_id")?,
                                mesh_name: text(i, "mesh_name"),
                                expires_at: num(i, "expires_at"),
                                max_uses: num(i, "max_uses") as u64,
                                uses_remaining: num(i, "uses_remaining") as u64,
                                status: text(i, "status").unwrap_or_default(),
                                created_at: num(i, "created_at"),
                            })
                        })
                        .collect();
                }
            }),
            cx,
        ) {
            return;
        }
        // What each listed peer and this machine share with each other.
        let _ = this.update(cx, |s, cx| s.load_all_peer_sharing(&id, cx));
    }

    let auth = rpc.request("_querymt/auth/status", json!({})).await;
    let profiles = rpc.request("_querymt/profiles", json!({})).await;
    apply(
        Box::new(move |rt| {
            rt.providers_loaded = true;
            rt.providers_error = auth.as_ref().err().map(ToString::to_string);
            if let Ok(v) = auth {
                (rt.providers, rt.mcp_servers) = parse_auth_status(&v);
            }
            if let Ok(v) = profiles {
                rt.profiles = parse_profiles(&v);
                rt.active_profile = v
                    .get("active_profile_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
        }),
        cx,
    );
    // The connectors are part of what open sessions send.
    let _ = this.update(cx, |s, cx| s.sync_mcp_snapshots(cx));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The next request the store sent, as JSON.
    fn next_request(requests: &async_channel::Receiver<String>) -> Value {
        serde_json::from_str(&requests.try_recv().expect("a request")).unwrap()
    }

    /// `querymt/models/changed` re-reads only the models (not capabilities
    /// or sessions), and takes the providers whose listing failed.
    #[gpui_kit::test]
    fn models_changed_rereads_the_models_and_their_errors(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        const ID: &str = "test-agent";
        let mut store = automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test(ID);
        let store = cx.update(|cx| cx.new(|_| store));

        store.update(cx, |s, cx| {
            s.notify_for_test(
                ID,
                "_querymt/models/changed",
                json!({"reason": "refresh_completed"}),
                cx,
            );
            // A second announcement during the read is queued, not sent.
            s.notify_for_test(ID, "querymt/models/changed", json!({}), cx);
        });
        cx.run_until_parked();
        let read = next_request(&requests);
        assert_eq!(read["method"], "_querymt/models");
        assert!(requests.try_recv().is_err(), "one read at a time");

        rpc.handle(
            &json!({"id": read["id"], "result": {
                "models": [{ "id": "anthropic/claude-x", "provider": "anthropic", "model": "claude-x" }],
                "meta": { "provider_errors": { "openai": "401 Unauthorized" } }
            }})
            .to_string(),
        );
        cx.run_until_parked();
        let info = next_request(&requests);
        assert_eq!(info["method"], "_querymt/modelInfo");
        rpc.handle(&json!({"id": info["id"], "result": {"models": {}}}).to_string());
        cx.run_until_parked();
        store.read_with(cx, |s, _| {
            let rt = s.runtime(ID).unwrap();
            assert_eq!(rt.models.len(), 1);
            assert_eq!(rt.models[0].id, "anthropic/claude-x");
            assert_eq!(
                rt.model_errors.get("openai").map(String::as_str),
                Some("401 Unauthorized")
            );
        });
        // The queued announcement is read now.
        assert_eq!(next_request(&requests)["method"], "_querymt/models");
    }

    /// The refresh button asks for the rebuilt catalog and takes its answer.
    #[gpui_kit::test]
    fn refresh_models_waits_for_the_rebuilt_catalog(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        const ID: &str = "test-agent";
        let mut store = automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test(ID);
        let store = cx.update(|cx| cx.new(|_| store));
        store.update(cx, |s, cx| {
            s.runtime_mut_for_test(ID)
                .model_errors
                .insert("anthropic".into(), "old".into());
            s.refresh_models(ID, cx);
        });
        cx.run_until_parked();
        let refresh = next_request(&requests);
        assert_eq!(refresh["method"], "_querymt/refreshModels");
        assert_eq!(refresh["params"]["wait_for_completion"], true);
        rpc.handle(
            &json!({"id": refresh["id"], "result": {
                "models": [], "meta": { "provider_errors": {} }
            }})
            .to_string(),
        );
        cx.run_until_parked();
        assert!(
            requests.try_recv().is_err(),
            "no fallback read and nothing to hydrate"
        );
        store.read_with(cx, |s, _| {
            assert!(
                s.runtime(ID).unwrap().model_errors.is_empty(),
                "errors cleared"
            );
        });
    }

    /// Every request the store sent so far, as JSON.
    fn sent_requests(requests: &async_channel::Receiver<String>) -> Vec<Value> {
        std::iter::from_fn(|| requests.try_recv().ok())
            .map(|r| serde_json::from_str(&r).unwrap())
            .collect()
    }

    /// Starts `load_details` for `ID` and answers its capabilities read;
    /// returns the first models read it sent.
    fn start_load_details(
        store: &gpui_kit::Entity<AgentsStore>,
        rpc: &Rc<crate::rpc::RpcClient>,
        requests: &async_channel::Receiver<String>,
        cx: &mut gpui_kit::TestAppContext,
    ) -> Value {
        const ID: &str = "test-agent";
        let details_rpc = rpc.clone();
        store.update(cx, |s, cx| {
            let generation = s.runtime(ID).unwrap().generation;
            cx.spawn(async move |this, cx| {
                load_details(this, ID.into(), generation, details_rpc, cx).await;
            })
            .detach();
        });
        cx.run_until_parked();
        let caps = next_request(requests);
        assert_eq!(caps["method"], "_querymt/capabilities");
        rpc.handle(&json!({"id": caps["id"], "result": {}}).to_string());
        cx.run_until_parked();
        let read = next_request(requests);
        assert_eq!(read["method"], "_querymt/models");
        read
    }

    /// The first models read is pending until its `modelInfo` came back: a
    /// `models/changed` meanwhile is read after it, not alongside it.
    #[gpui_kit::test]
    fn models_changed_during_the_first_read_waits_for_its_model_info(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::AppContext as _;
        const ID: &str = "test-agent";
        let mut store = automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test(ID);
        let store = cx.update(|cx| cx.new(|_| store));
        let read = start_load_details(&store, &rpc, &requests, cx);

        store.update(cx, |s, cx| {
            s.notify_for_test(ID, "querymt/models/changed", json!({}), cx);
        });
        cx.run_until_parked();
        assert!(requests.try_recv().is_err(), "queued behind the first read");
        rpc.handle(
            &json!({"id": read["id"], "result": {
                "models": [{ "id": "anthropic/claude-a", "provider": "anthropic", "model": "claude-a" }]
            }})
            .to_string(),
        );
        cx.run_until_parked();
        let info = next_request(&requests);
        assert_eq!(info["method"], "_querymt/modelInfo");
        store.update(cx, |s, cx| {
            assert!(s.runtime(ID).unwrap().pending.contains("models"));
            // Also during the hydration: still queued, not sent.
            s.notify_for_test(ID, "querymt/models/changed", json!({}), cx);
        });
        cx.run_until_parked();
        assert!(requests.try_recv().is_err(), "queued during the modelInfo");

        rpc.handle(&json!({"id": info["id"], "result": {"models": {}}}).to_string());
        cx.run_until_parked();
        let sent = sent_requests(&requests);
        assert_eq!(
            sent.iter()
                .filter(|r| r["method"] == "_querymt/models")
                .count(),
            1,
            "the queued change is read once, after the first read: {sent:?}"
        );
    }

    /// A catalog a later read applied (here a refresh) is not replaced by
    /// the first read's late `modelInfo` answer, nor are its errors.
    #[gpui_kit::test]
    fn the_first_read_does_not_replace_a_later_catalog(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        const ID: &str = "test-agent";
        let mut store = automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test(ID);
        let store = cx.update(|cx| cx.new(|_| store));
        let read = start_load_details(&store, &rpc, &requests, cx);

        rpc.handle(
            &json!({"id": read["id"], "result": {
                "models": [{ "id": "anthropic/claude-a", "provider": "anthropic", "model": "claude-a" }],
                "meta": { "provider_errors": { "openai": "old" } }
            }})
            .to_string(),
        );
        cx.run_until_parked();
        let first_info = next_request(&requests);
        assert_eq!(first_info["method"], "_querymt/modelInfo");

        store.update(cx, |s, cx| s.refresh_models(ID, cx));
        cx.run_until_parked();
        let refresh = next_request(&requests);
        assert_eq!(refresh["method"], "_querymt/refreshModels");
        rpc.handle(
            &json!({"id": refresh["id"], "result": {
                "models": [{ "id": "openai/gpt-b", "provider": "openai", "model": "gpt-b" }],
                "meta": { "provider_errors": {} }
            }})
            .to_string(),
        );
        cx.run_until_parked();
        let refresh_info = next_request(&requests);
        assert_eq!(refresh_info["method"], "_querymt/modelInfo");
        rpc.handle(&json!({"id": refresh_info["id"], "result": {"models": {}}}).to_string());
        cx.run_until_parked();

        // The first read's hydration answers last.
        rpc.handle(&json!({"id": first_info["id"], "result": {"models": {}}}).to_string());
        cx.run_until_parked();
        store.read_with(cx, |s, _| {
            let rt = s.runtime(ID).unwrap();
            let ids: Vec<_> = rt.models.iter().map(|m| m.id.as_str()).collect();
            assert_eq!(ids, ["openai/gpt-b"]);
            assert!(rt.model_errors.is_empty(), "{:?}", rt.model_errors);
            assert!(!rt.pending.contains("models"));
        });
    }

    #[test]
    fn provider_errors_are_read_from_the_meta() {
        let errors = parse_provider_errors(&json!({
            "meta": { "provider_errors": { "a": "boom", "b": 3 } }
        }));
        assert_eq!(errors.len(), 1, "non-text errors are ignored");
        assert_eq!(errors["a"], "boom");
        assert!(parse_provider_errors(&json!({ "models": [] })).is_empty());
    }

    #[gpui_kit::test]
    fn rendered_messages_share_exact_discovery(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let agent = "test-agent";
        let id = "01a17a64-9b92-7769-9277-2cebc12467da";
        let other = "01a17a64-9b92-7769-9277-2cebc12467db";
        let store = cx.new(|_| automations::schedule_ui_fixture());
        let (rpc, requests) = cx.update(|cx| {
            store.update(cx, |s, _| {
                let pair = s.rpc_for_test(agent);
                s.runtime.get_mut(agent).unwrap().capabilities =
                    Some(json!({"methods": ["querymt/session/lookup"]}));
                pair
            })
        });
        let discover = |cx: &mut gpui_kit::TestAppContext, ids: &[&str]| {
            cx.update(|cx| {
                store.update(cx, |s, cx| {
                    s.discover_delegate_references(
                        agent,
                        &ids.iter().map(|id| id.to_string()).collect::<Vec<_>>(),
                        cx,
                    )
                })
            });
            cx.run_until_parked();
        };
        discover(cx, &[id]);
        discover(cx, &[id, other]);
        cx.executor().advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
        let req: Value = serde_json::from_str(&requests.try_recv().unwrap()).unwrap();
        assert_eq!(req["method"], "_querymt/session/lookup");
        let ids = req["params"]["sessionIds"].as_array().unwrap();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&json!(id)) && ids.contains(&json!(other)));
        assert!(req["params"].get("includeLastTurn").is_none());
        discover(cx, &[other]);
        assert!(requests.is_empty());
        rpc.handle(&json!({"id": req["id"], "result": {"sessions": [
            {"sessionId": id, "status": "found", "location": "local", "title": "Delegate", "cwd": "/work", "forkOrigin": "delegation"},
            {"sessionId": other, "status": "notFound"}
        ]}}).to_string());
        cx.run_until_parked();
        cx.update(|cx| {
            let store = store.read(cx);
            assert_eq!(store.session_reference(agent, id).unwrap().cwd, "/work");
            assert!(store.session_reference(agent, other).is_none());
            assert!(store.all_sessions().is_empty());
        });
        discover(cx, &[id, other]);
        assert!(requests.is_empty());
    }

    #[gpui_kit::test]
    fn a_local_glance_is_reused_until_invalidated(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let agent = "test-agent";
        let id = "01a17a64-9b92-7769-9277-2cebc12467da";
        let store = cx.new(|_| automations::schedule_ui_fixture());
        let (rpc, requests) = cx.update(|cx| {
            store.update(cx, |s, _| {
                let pair = s.rpc_for_test(agent);
                s.runtime_mut_for_test(agent).capabilities =
                    Some(json!({"methods": ["querymt/session/lookup"]}));
                pair
            })
        });
        let summary = SessionSummary::from_list_entry(agent, &json!({"sessionId": id}));
        let request = |cx: &mut gpui_kit::TestAppContext| {
            cx.update(|cx| store.update(cx, |s, cx| s.load_reference_glance(&summary, cx).unwrap()))
        };
        let mut first = request(cx);
        cx.run_until_parked();
        let req: Value = serde_json::from_str(&requests.try_recv().unwrap()).unwrap();
        rpc.handle(&json!({"id": req["id"], "result": {"sessions": [{"sessionId": id, "status": "found", "location": "local", "title": null, "cwd": null, "lastTurn": {"completedAt": "2026-01-01T00:00:00Z", "replyExcerpt": "done"}}]}}).to_string());
        cx.run_until_parked();
        assert!(
            first
                .try_recv()
                .unwrap()
                .unwrap()
                .unwrap()
                .last_turn
                .is_some()
        );
        let mut cached = request(cx);
        assert!(
            cached
                .try_recv()
                .unwrap()
                .unwrap()
                .unwrap()
                .last_turn
                .is_some()
        );
        assert!(requests.is_empty());
        cx.update(|cx| {
            store.update(cx, |s, _| {
                s.invalidate_reference_glance(&SessionKey::new(agent, id))
            })
        });
        let _fresh = request(cx);
        cx.run_until_parked();
        assert!(
            requests.try_recv().is_ok(),
            "a rewritten session must be read again"
        );
    }

    #[gpui_kit::test]
    fn an_older_agent_keeps_known_references_usable(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let agent = "test-agent";
        let known = "01a17a64-9b92-7769-9277-2cebc12467da";
        let unknown = "01a17a64-9b92-7769-9277-2cebc12467db";
        let store = cx.new(|_| automations::schedule_ui_fixture());
        let (_rpc, requests) =
            cx.update(|cx| {
                store.update(cx, |s, cx| {
                    let pair = s.rpc_for_test(agent);
                    s.runtime.get_mut(agent).unwrap().sessions.push(
                        SessionSummary::from_list_entry(agent, &json!({"sessionId": known})),
                    );
                    s.discover_delegate_references(agent, &[known.into(), unknown.into()], cx);
                    pair
                })
            });
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.update(|cx| {
            let s = store.read(cx);
            assert!(s.session_reference(agent, known).is_some());
            assert!(s.session_reference(agent, unknown).is_none());
        });
        assert!(requests.is_empty());
    }

    #[test]
    fn owning_connection_wins_without_guessing_across_connections() {
        let id = "01a17a64-9b92-7769-9277-2cebc12467da";
        let mut store = automations::schedule_ui_fixture();
        let listed = |agent| AgentRuntime {
            state: ConnState::Connected,
            sessions: vec![SessionSummary::from_list_entry(
                agent,
                &json!({"sessionId": id}),
            )],
            ..AgentRuntime::default()
        };
        store.runtime.insert("a".into(), listed("a"));
        assert_eq!(
            store.session_reference("test-agent", id).unwrap().agent_id,
            "a"
        );
        store.runtime.insert("b".into(), listed("b"));
        assert!(store.session_reference("test-agent", id).is_none());
        assert_eq!(
            store
                .session_reference("b", &id.to_ascii_uppercase())
                .unwrap()
                .agent_id,
            "b"
        );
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
    fn reconnect_backs_off_like_the_web_client() {
        let ms: Vec<u128> = (0..8).map(|a| reconnect_delay(a).as_millis()).collect();
        assert_eq!(ms, [250, 500, 1000, 2000, 4000, 8000, 8000, 8000]);
    }

    /// An extension call answered after its connection was replaced changes
    /// nothing: no error, no `then`, and the same action started on the new
    /// connection stays pending.
    #[gpui_kit::test]
    fn ext_answer_from_an_old_connection_is_ignored(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let store = cx.new(|_| automations::schedule_ui_fixture());
        let (old_rpc, old_requests) =
            cx.update(|cx| store.update(cx, |s, _| s.rpc_for_test("test-agent")));
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.create_invite("test-agent", "1h", None, None, cx)
            })
        });
        cx.run_until_parked();
        let old_invite: Value = serde_json::from_str(&old_requests.try_recv().unwrap()).unwrap();

        // Reconnect: the old request fails as the old client closes, and the
        // same action starts on the new connection before that failure lands.
        let (rpc, requests) = cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.disconnect("test-agent", cx);
                let link = s.rpc_for_test("test-agent");
                s.runtime_mut_for_test("test-agent").state = ConnState::Connected;
                s.create_invite("test-agent", "1h", None, None, cx);
                link
            })
        });
        cx.run_until_parked();
        // A late answer to the old request cannot reach the new client either.
        old_rpc.handle(&json!({ "id": old_invite["id"], "result": { "url": "old" } }).to_string());
        cx.run_until_parked();
        cx.update(|cx| {
            let rt = store.read(cx).runtime("test-agent").unwrap();
            assert_eq!(rt.action_error, None, "the old failure is not reported");
            assert!(
                rt.pending.contains("invite"),
                "the new call is still in flight"
            );
            assert_eq!(rt.last_invite, None);
        });

        // The current connection's answer applies as usual.
        let invite: Value = serde_json::from_str(&requests.try_recv().unwrap()).unwrap();
        assert_eq!(invite["method"], "_querymt/mesh/createInvite");
        rpc.handle(&json!({ "id": invite["id"], "result": { "url": "new" } }).to_string());
        cx.run_until_parked();
        cx.update(|cx| {
            let rt = store.read(cx).runtime("test-agent").unwrap();
            assert!(!rt.pending.contains("invite"));
            assert_eq!(rt.last_invite.as_deref(), Some("new"));
        });
    }

    /// `Create invite` asks for a single-use invite named after this machine,
    /// and the link can be shown again from its pending row.
    #[gpui_kit::test]
    fn creating_an_invite_sends_name_ttl_and_one_use(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let mut store = automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        store.runtime_mut_for_test("test-agent").mesh = Some(MeshStatus {
            enabled: true,
            hostname: Some("studio.local".into()),
            ..Default::default()
        });
        let store = cx.new(|_| store);
        store.update(cx, |s, cx| s.create_invite_here("test-agent", "24h", cx));
        cx.run_until_parked();
        let request = next_request(&requests);
        assert_eq!(request["method"], "_querymt/mesh/createInvite");
        assert_eq!(
            request["params"],
            json!({ "ttl": "24h", "max_uses": 1, "mesh_name": "studio.local" })
        );
        rpc.handle(
            &json!({ "id": request["id"], "result": { "url": "qmt://mesh/join/T", "invite_id": "i1" } })
                .to_string(),
        );
        cx.run_until_parked();
        store.update(cx, |s, cx| {
            let rt = s.runtime("test-agent").unwrap();
            assert_eq!(rt.last_invite.as_deref(), Some("qmt://mesh/join/T"));
            s.dismiss_invite("test-agent", cx);
            assert!(s.show_invite_link("test-agent", "i1", cx));
            assert!(!s.show_invite_link("test-agent", "older", cx));
            assert_eq!(
                s.runtime("test-agent").unwrap().last_invite.as_deref(),
                Some("qmt://mesh/join/T")
            );
        });
    }

    /// The Invite dialog was closed while an invite was being created: its
    /// answers (a link or a failure) do not show in the next dialog, which
    /// starts on its form, but the created invite's link can be shown again.
    #[gpui_kit::test]
    fn a_closed_invite_dialogs_answer_stays_out_of_the_next(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let mut store = automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let store = cx.new(|_| store);
        for answer in [
            json!({ "result": { "url": "qmt://mesh/join/T", "invite_id": "i1" } }),
            json!({ "error": { "code": -32000, "message": "mesh is full" } }),
        ] {
            store.update(cx, |s, cx| s.create_invite_here("test-agent", "24h", cx));
            cx.run_until_parked();
            // Past the re-read that followed the created invite.
            let request = std::iter::from_fn(|| requests.try_recv().ok())
                .map(|m| serde_json::from_str::<Value>(&m).unwrap())
                .find(|m| m["method"] == "_querymt/mesh/createInvite")
                .expect("the create request");
            // Closed, then opened again before the answer.
            store.update(cx, |s, cx| s.dismiss_invite("test-agent", cx));
            let mut reply = answer.clone();
            reply["id"] = request["id"].clone();
            rpc.handle(&reply.to_string());
            cx.run_until_parked();
            store.read_with(cx, |s, _| {
                let rt = s.runtime("test-agent").unwrap();
                assert_eq!(rt.last_invite, None);
                assert_eq!(rt.invite_error, None);
                assert!(!s.is_pending("test-agent", "invite"));
            });
        }
        assert!(store.update(cx, |s, cx| s.show_invite_link("test-agent", "i1", cx)));
    }

    /// A refused invite is reported to the dialog, not the page, and the
    /// request is not pending any more.
    #[gpui_kit::test]
    fn a_failed_invite_keeps_the_choices(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let mut store = automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let store = cx.new(|_| store);
        store.update(cx, |s, cx| s.create_invite_here("test-agent", "168h", cx));
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.is_pending("test-agent", "invite")));
        let request = next_request(&requests);
        rpc.handle(
            &json!({ "id": request["id"], "error": { "code": -32000, "message": "mesh is full" } })
                .to_string(),
        );
        cx.run_until_parked();
        store.read_with(cx, |s, _| {
            let rt = s.runtime("test-agent").unwrap();
            assert_eq!(rt.invite_error.as_deref(), Some("mesh is full"));
            assert_eq!(rt.action_error, None, "not on the page banner");
            assert_eq!(rt.last_invite, None);
            assert!(!s.is_pending("test-agent", "invite"));
        });
        // Trying again clears the old reason while it runs.
        store.update(cx, |s, cx| s.create_invite_here("test-agent", "168h", cx));
        assert_eq!(
            store.read_with(cx, |s, _| s
                .runtime("test-agent")
                .unwrap()
                .invite_error
                .clone()),
            None
        );
    }

    #[test]
    fn applied_reasoning_level_reaches_the_new_session_options() {
        let option = |current: &str| {
            json!({ "id": "reasoning_effort", "type": "select", "currentValue": current,
                    "options": [{ "value": "auto" }, { "value": "high" }] })
        };
        // The agent acknowledges without an option list: set the value ourselves.
        let mut options = vec![option("auto")];
        apply_option_value(&mut options, &json!({}), "reasoning_effort", "high");
        assert_eq!(options[0]["currentValue"], "high");
        // The agent returns fresh options: trust them.
        let mut options = vec![option("auto")];
        let resp = json!({ "configOptions": [option("high")] });
        apply_option_value(&mut options, &resp, "reasoning_effort", "low");
        assert_eq!(options[0]["currentValue"], "high");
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

    fn attachment(name: &str, mime: &str) -> Attachment {
        Attachment {
            id: format!("id-{name}"),
            name: name.into(),
            mime: mime.into(),
            size: 3,
            data: "AAA".into(),
            image: None,
        }
    }

    #[test]
    fn image_send_mode_controls_how_images_are_encoded() {
        let files = [
            attachment("a.png", "image/png"),
            attachment("b.txt", "text/plain"),
        ];
        let kinds = |mode| -> Vec<String> {
            prompt_content("hi", &files, mode)
                .iter()
                .map(|b| b["type"].as_str().unwrap_or_default().to_string())
                .collect()
        };
        assert_eq!(kinds(ImageSendMode::Image), ["text", "image", "resource"]);
        assert_eq!(
            kinds(ImageSendMode::Resource),
            ["text", "resource", "resource"]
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

    #[test]
    fn same_model_on_two_machines_stays_distinct() {
        let models = parse_models(&json!({ "models": [
            { "id": "codex/gpt-6.1-sol", "provider": "codex", "model": "gpt-6.1-sol" },
            { "id": "codex/gpt-6.1-sol", "provider": "codex", "model": "gpt-6.1-sol",
              "node_id": "peer-thor", "node_label": "thor" },
        ]}));
        let (local, remote) = (&models[0], &models[1]);
        assert_eq!(local.key(), "codex/gpt-6.1-sol");
        assert_ne!(local.key(), remote.key());
        assert_eq!(
            find_model(&models, &remote.key()).unwrap().node.as_deref(),
            Some("thor")
        );
        assert!(find_model(&models, &local.key()).unwrap().node_id.is_none());
        // A bare id saved before keys had nodes prefers the agent's own model.
        assert!(find_model(&models[1..], "codex/gpt-6.1-sol").is_some());
        assert_eq!(remote.describe(), "gpt-6.1-sol from codex on thor");

        let mut store = automations::schedule_ui_fixture();
        store.runtime.entry("a".into()).or_default().models = models.clone();
        store.note_pick("a", None, &remote.key());
        store.note_pick("a", None, &local.key());
        let recent: Vec<String> = store.recent_models("a").iter().map(|m| m.key()).collect();
        assert_eq!(recent, [local.key(), remote.key()]);
    }

    // ---- models per mode (change `gpui-mode-models`) ----

    /// A store whose agent `a` offers the models `ids` (a mesh node's copy of
    /// `qwen3` is `thor/qwen3`).
    fn model_store(ids: &[&str]) -> AgentsStore {
        let entries: Vec<Value> = ids
            .iter()
            .map(|id| match id.strip_prefix("thor/") {
                Some(bare) => json!({ "id": bare, "provider": "p", "model": bare,
                                      "node_id": "peer-thor", "node_label": "thor" }),
                None => json!({ "id": id, "provider": "p", "model": id }),
            })
            .collect();
        let mut store = automations::schedule_ui_fixture();
        store.runtime.entry("a".into()).or_default().models =
            parse_models(&json!({ "models": entries }));
        store
    }

    fn picked(store: &AgentsStore, mode: &str) -> Option<String> {
        store.mode_pick("a", mode).map(Model::key)
    }

    #[test]
    fn mode_model_after_a_restart() {
        let mut store = model_store(&["m1", "m2"]);
        store.note_pick("a", Some("plan"), "m1");
        store.note_pick("a", Some("build"), "m2");
        let text = serde_json::to_string(&store.prefs).unwrap();
        assert!(text.contains("mode_picks"));
        let back: Prefs = serde_json::from_str(&text).unwrap();
        assert_eq!(back.mode_picks, store.prefs.mode_picks);
        assert_eq!(back.recent_models, store.prefs.recent_models);
        store.prefs = back;
        assert_eq!(picked(&store, "plan").as_deref(), Some("m1"));
        assert_eq!(picked(&store, "build").as_deref(), Some("m2"));
    }

    /// A file written without the key, or by the first implementation (with
    /// `mode_models` lists), gives no mode a model.
    #[test]
    fn preferences_without_the_key() {
        let prefs: Prefs = serde_json::from_str(
            r#"{"launch_models":{"a":"m1"},"recent_models":{"a":["m1"]},
                "mode_models":{"a":{"plan":["m0"]}}}"#,
        )
        .unwrap();
        assert!(prefs.mode_picks.is_empty());
        let mut store = model_store(&["m0", "m1"]);
        store.prefs = prefs;
        for mode in ["build", "plan", "review"] {
            assert!(store.mode_pick("a", mode).is_none());
            assert_eq!(
                store.launch_model("a", mode).map(Model::key).as_deref(),
                Some("m1")
            );
        }
    }

    #[test]
    fn a_pick_is_recent_and_the_modes_model() {
        let mut store = model_store(&[]);
        for id in ["a", "b", "c", "d", "e", "f"] {
            store.note_pick("a", Some("build"), id);
        }
        assert_eq!(store.prefs.mode_picks["a"]["build"], "f");
        assert_eq!(store.prefs.recent_models["a"], ["f", "e", "d", "c", "b"]);
        // Without a mode only the recent list changes.
        store.note_pick("a", None, "c");
        assert_eq!(store.prefs.recent_models["a"], ["c", "f", "e", "d", "b"]);
        assert_eq!(store.prefs.mode_picks["a"]["build"], "f");
    }

    #[test]
    fn same_model_on_two_machines() {
        let mut store = model_store(&["qwen3", "thor/qwen3"]);
        let thor = store.models("a")[1].key();
        assert_ne!(thor, "qwen3");
        store.note_pick("a", Some("build"), &thor);
        let best = store.mode_pick("a", "build").unwrap();
        assert_eq!(best.node_id.as_deref(), Some("peer-thor"));
        assert_eq!(store.prefs.mode_picks["a"]["build"], thor);
    }

    #[test]
    fn model_no_longer_offered() {
        let mut store = model_store(&["a", "b"]);
        store.prefs.launch_models.insert("a".into(), "b".into());
        store.note_pick("a", Some("plan"), "a");
        let shown = |s: &AgentsStore| s.launch_model("a", "plan").map(Model::key);
        assert_eq!(shown(&store).as_deref(), Some("a"));
        let all = store.runtime["a"].models.clone();
        store.runtime.get_mut("a").unwrap().models = all[1..].to_vec();
        assert_eq!(shown(&store).as_deref(), Some("b"));
        assert_eq!(store.prefs.mode_picks["a"]["plan"], "a", "kept");
        store.runtime.get_mut("a").unwrap().models = all;
        assert_eq!(shown(&store).as_deref(), Some("a"));
    }

    #[test]
    fn mode_without_a_model() {
        let mut store = model_store(&["m0", "m1"]);
        let shown = |s: &AgentsStore, mode: &str| s.launch_model("a", mode).map(Model::key);
        assert_eq!(
            shown(&store, "review").as_deref(),
            Some("m0"),
            "first model"
        );
        store.prefs.launch_models.insert("a".into(), "m1".into());
        assert_eq!(
            shown(&store, "review").as_deref(),
            Some("m1"),
            "launch model"
        );
        store.note_pick("a", Some("plan"), "m0");
        assert_eq!(shown(&store, "plan").as_deref(), Some("m0"));
        assert_eq!(shown(&store, "review").as_deref(), Some("m1"));
        // An explicit choice still goes first.
        let chosen = store
            .model_to_launch("a", "plan", Some("m1"))
            .map(Model::key);
        assert_eq!(chosen.as_deref(), Some("m1"));
    }

    /// A mode's model whose machine is gone is absent, not replaced by the
    /// same model on another machine.
    #[test]
    fn a_mode_model_on_a_gone_machine_is_not_replaced() {
        let mut store = model_store(&["qwen3", "thor/qwen3", "m1"]);
        store.note_pick("a", Some("build"), "qwen3");
        let all = store.runtime["a"].models.clone();
        store.runtime.get_mut("a").unwrap().models = all[1..].to_vec();
        assert!(store.mode_pick("a", "build").is_none());
    }

    #[gpui_kit::test]
    fn deleted_agent(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let store = cx.new(|_| model_store(&["m1"]));
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.note_pick("a", Some("plan"), "m1");
                s.note_pick("test-agent", Some("plan"), "m1");
                s.delete_config("test-agent", cx);
            })
        });
        cx.update(|cx| {
            let prefs = &store.read(cx).prefs;
            assert!(!prefs.mode_picks.contains_key("test-agent"));
            assert!(
                prefs.mode_picks.contains_key("a"),
                "other agents keep theirs"
            );
        });
    }

    #[test]
    fn session_tracks_the_machine_of_its_model() {
        let option = |node: Option<&str>| {
            let mut entry = json!({ "id": "codex/m", "provider": "codex", "model": "m" });
            if let Some(node) = node {
                entry["node_id"] = json!(node);
            }
            json!([{ "id": "model", "type": "select", "currentValue": "codex/m",
                     "_meta": { "querymt": { "modelEntry": entry } } }])
        };
        let mut view = crate::session::SessionView::default();
        view.apply_config(Some(&option(Some("peer-thor"))));
        assert_eq!(view.model_node.as_deref(), Some("peer-thor"));
        // A confirmation without the entry keeps the machine of the same model…
        view.apply_config(Some(&json!([{ "id": "model", "currentValue": "codex/m" }])));
        assert_eq!(view.model_node.as_deref(), Some("peer-thor"));
        // …and drops it for another model.
        view.apply_config(Some(&json!([{ "id": "model", "currentValue": "codex/n" }])));
        assert!(view.model_node.is_none());
        view.apply_config(Some(&option(None)));
        assert!(view.model_node.is_none());
    }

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

    fn question(multiple: bool) -> Value {
        let choices = json!([
            { "const": "A", "title": "A", "_meta": { "querymt": { "description": "first" } } },
            { "const": "B", "title": "B", "_meta": { "querymt": { "description": "B" } } },
        ]);
        let selection = if multiple {
            json!({ "type": "array", "title": "Checks", "description": "Which?", "items": { "anyOf": choices } })
        } else {
            json!({ "type": "string", "title": "Pick", "description": "Which?", "oneOf": choices })
        };
        json!({
            "sessionId": "s1", "mode": "form", "message": "Which?",
            "requestedSchema": { "type": "object", "properties": { "selection": selection }, "required": ["selection"] },
            "_meta": { "querymt": { "elicitation_id": "q1", "source": "builtin:question" } }
        })
    }

    #[test]
    fn question_parses_options_descriptions_and_custom() {
        for multiple in [false, true] {
            let r =
                parse_request("a", json!(7), "elicitation/create", &question(multiple)).unwrap();
            assert_eq!(r.key, "a:q1");
            assert!(r.answerable() && r.stable);
            let f = &r.fields()[0];
            assert_eq!(
                f.kind,
                if multiple {
                    FieldKind::Array
                } else {
                    FieldKind::String
                }
            );
            assert!(f.required && f.allow_custom);
            assert_eq!(f.options.len(), 2);
            assert_eq!(f.options[0].description.as_deref(), Some("first"));
            // A description equal to the label adds nothing.
            assert_eq!(f.options[1].description, None);
            assert_eq!(
                r.drafts[0].value,
                if multiple { json!([]) } else { json!("") }
            );
            let labels: Vec<_> = r.actions().into_iter().map(|a| a.label).collect();
            assert_eq!(labels, ["Submit", "Decline", "Cancel"]);
        }
    }

    #[test]
    fn multi_select_answers_are_arrays_and_custom_is_wrapped() {
        let r = parse_request("a", json!(1), "elicitation/create", &question(true)).unwrap();
        let fields = r.fields();
        let empty = [FieldDraft {
            value: json!([]),
            custom: None,
        }];
        assert_eq!(
            elicitation_content(fields, &empty).unwrap_err(),
            "Please complete Checks."
        );
        let picked = [FieldDraft {
            value: json!(["A", "B"]),
            custom: None,
        }];
        assert_eq!(
            elicitation_content(fields, &picked).unwrap(),
            json!({ "selection": ["A", "B"] })
        );
        let custom = [FieldDraft {
            value: json!([]),
            custom: Some(" mine ".into()),
        }];
        assert_eq!(
            elicitation_content(fields, &custom).unwrap(),
            json!({ "selection": ["mine"] })
        );
        let blank = [FieldDraft {
            value: json!([]),
            custom: Some("  ".into()),
        }];
        assert_eq!(
            elicitation_content(fields, &blank).unwrap_err(),
            "Please enter a custom response."
        );

        let single = parse_request("a", json!(1), "elicitation/create", &question(false)).unwrap();
        let custom = [FieldDraft {
            value: json!(""),
            custom: Some("other".into()),
        }];
        assert_eq!(
            elicitation_content(single.fields(), &custom).unwrap(),
            json!({ "selection": "other" })
        );
    }

    #[test]
    fn form_fields_keep_types_and_reject_unknown_ones() {
        let params = json!({
            "mode": "form", "message": "m",
            "requestedSchema": { "title": "Setup", "properties": {
                "name": { "type": "string" }, "n": { "type": "integer" },
                "ok": { "type": "boolean", "default": true }
            }, "required": ["name"] }
        });
        let r = parse_request("a", json!(1), "elicitation/create", &params).unwrap();
        assert_eq!(r.title, "Setup");
        assert!(!r.stable && r.key == "a:rpc:1");
        let kinds: Vec<_> = r.fields().iter().map(|f| f.kind).collect();
        assert_eq!(
            kinds,
            [FieldKind::String, FieldKind::Integer, FieldKind::Boolean]
        );
        let drafts = [
            FieldDraft {
                value: json!("x"),
                custom: None,
            },
            FieldDraft {
                value: json!("4.5"),
                custom: None,
            },
            FieldDraft {
                value: json!(true),
                custom: None,
            },
        ];
        assert_eq!(
            elicitation_content(r.fields(), &drafts).unwrap_err(),
            "n must be a whole number."
        );

        let odd = json!({ "mode": "form", "message": "m",
            "requestedSchema": { "properties": { "x": { "type": "object" } } } });
        let r = parse_request("a", json!(2), "elicitation/create", &odd).unwrap();
        assert!(matches!(
            r.kind,
            RequestKind::Elicitation {
                unsupported: true,
                ..
            }
        ));
        let labels: Vec<_> = r.actions().into_iter().map(|a| a.label).collect();
        assert_eq!(labels, ["Decline", "Cancel"]);
    }

    #[test]
    fn permission_keys_use_interaction_id_and_primary_allow() {
        let params = json!({
            "sessionId": "s", "toolCall": { "toolCallId": "t1", "title": "Run ls", "kind": "execute" },
            "options": [
                { "optionId": "r", "name": "Reject", "kind": "reject_once" },
                { "optionId": "o", "name": "Allow", "kind": "allow_once" }
            ],
            "_meta": { "querymt": { "interaction_id": "i9" } }
        });
        let r = parse_request("a", json!(3), "session/request_permission", &params).unwrap();
        assert_eq!(r.key, "a:i9");
        assert!(r.detail.contains("(execute)"));
        let primary: Vec<_> = r.actions().into_iter().map(|a| a.primary).collect();
        assert_eq!(primary, [false, true]);
    }

    // Accepting a delegate's result: titled by what it does, with what it
    // would merge, and buttons that say so (same option ids).
    #[test]
    fn an_acceptance_asks_to_accept_its_result() {
        let params = json!({
            "sessionId": "s", "toolCall": { "toolCallId": "t1",
                "title": "Run accept_delegation_result", "kind": "edit",
                "rawInput": { "delegation_id": "d1", "result_commit": "4f1c9e2" } },
            "options": [
                { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                { "optionId": "allow_session", "name": "Allow for this session",
                  "kind": "allow_always" },
                { "optionId": "reject", "name": "Reject", "kind": "reject_once" }
            ],
            "_meta": { "querymt": { "interaction_id": "i9", "acceptReview": {
                "resultCommit": "4f1c9e27d0",
                "changedPaths": [{ "path": "src/cache.rs", "kind": "added" }] } } }
        });
        let r = parse_request("a", json!(3), "session/request_permission", &params).unwrap();
        assert_eq!(r.title, "Accept result");
        let RequestKind::Permission {
            accept: Some(ask), ..
        } = &r.kind
        else {
            panic!("an acceptance");
        };
        assert_eq!(ask.changed.len(), 1);
        let actions: Vec<_> = r
            .actions()
            .into_iter()
            .map(|a| (a.id, a.label, a.primary))
            .collect();
        assert_eq!(
            actions,
            [
                ("allow_once".into(), "Accept".into(), true),
                (
                    "allow_session".into(),
                    "Accept all in this session".into(),
                    false
                ),
                ("reject".into(), "Reject".into(), false),
            ]
        );
    }

    #[test]
    fn recovery_only_over_secure_or_loopback() {
        let ws = |address: &str, secure| Endpoint::WebSocket {
            address: address.into(),
            secure,
        };
        assert!(recovery_transport_ok(&ws("127.0.0.1:3030", false)));
        assert!(recovery_transport_ok(&ws("[::1]:3030", false)));
        assert!(recovery_transport_ok(&ws("example.com:443", true)));
        assert!(!recovery_transport_ok(&ws("10.0.0.2:3030", false)));
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod seed_tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::PathBuf;

    /// A temp dir with an app executable directory and a PATH directory.
    struct Env {
        root: tempfile::TempDir,
    }

    impl Env {
        fn new() -> Self {
            Self {
                root: tempfile::tempdir().unwrap(),
            }
        }

        fn touch(&self, rel: &str) {
            let path = self.root.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"").unwrap();
        }

        fn exe(&self) -> PathBuf {
            self.root.path().join("app").join("querymt-gpui")
        }

        fn path_var(&self) -> OsString {
            std::env::join_paths([self.root.path().join("bin")]).unwrap()
        }

        fn seed(&self, suffix: &str) -> Option<AgentConfig> {
            local_qmtcode_seed(Some(&self.exe()), Some(&self.path_var()), suffix)
        }
    }

    const SUFFIX: &str = std::env::consts::EXE_SUFFIX;

    fn ws_seed() -> AgentConfig {
        AgentConfig {
            id: "ws-host:1234".into(),
            name: "host:1234".into(),
            endpoint: Endpoint::WebSocket {
                address: "host:1234".into(),
                secure: false,
            },
            auto_start: true,
            host_managed: false,
        }
    }

    fn local_seed() -> AgentConfig {
        AgentConfig {
            id: LOCAL_QMTCODE_ID.into(),
            name: "Local qmtcode".into(),
            endpoint: Endpoint::Process {
                command: "qmtcode --acp".into(),
            },
            auto_start: false,
            host_managed: false,
        }
    }

    fn ids(configs: &[AgentConfig]) -> Vec<&str> {
        configs.iter().map(|c| c.id.as_str()).collect()
    }

    /// The app is renamed "QueryMT Desktop", but its state stays where the
    /// earlier builds wrote it: nothing in the path follows the bundle name
    /// or identifier.
    #[test]
    fn user_state_survives_the_rename() {
        let path = state_path().expect("a config directory");
        assert!(
            path.ends_with(std::path::Path::new("querymt-gpui").join("state.json")),
            "{}",
            path.display()
        );
    }

    #[test]
    fn bundled_qmtcode_seeds_the_local_agent() {
        let env = Env::new();
        env.touch(&format!("app/qmtcode{SUFFIX}"));
        let seed = env.seed(SUFFIX).expect("seeded");
        assert_eq!(seed.id, "local-qmtcode");
        assert_eq!(seed.name, "Local qmtcode");
        assert_eq!(
            seed.endpoint,
            Endpoint::Process {
                command: "qmtcode --acp".into()
            }
        );
        assert!(seed.auto_start);
        let (configs, ..) = startup_state(None, vec![seed]);
        assert_eq!(ids(&configs), ["local-qmtcode"]);
    }

    /// Mesh is a word in the local agent's command line: the same agent with
    /// mesh on must not be seeded a second time, whatever its id.
    #[test]
    fn the_local_agent_with_mesh_on_is_not_seeded_again() {
        let saved = |id: &str| Persisted {
            configs: vec![AgentConfig {
                id: id.into(),
                endpoint: Endpoint::Process {
                    command: "qmtcode --acp --mesh".into(),
                },
                ..local_seed()
            }],
            ..Default::default()
        };
        let (configs, ..) = startup_state(Some(saved("qmtcode-1700000000000")), vec![local_seed()]);
        assert_eq!(ids(&configs), ["qmtcode-1700000000000"]);
        // The seeded agent itself keeps its id when mesh is turned on.
        let (configs, ..) = startup_state(Some(saved(LOCAL_QMTCODE_ID)), vec![local_seed()]);
        assert_eq!(ids(&configs), [LOCAL_QMTCODE_ID]);
    }

    #[test]
    fn windows_path_qmtcode_seeds_the_local_agent() {
        let env = Env::new();
        // A suffix-less file is not a Windows executable.
        env.touch("bin/qmtcode");
        assert!(env.seed(".exe").is_none());
        env.touch("bin/qmtcode.exe");
        assert_eq!(env.seed(".exe").unwrap().id, "local-qmtcode");
    }

    #[test]
    fn nothing_to_seed_without_qmtcode() {
        let env = Env::new();
        assert!(env.seed(SUFFIX).is_none());
        let (configs, ..) = startup_state(None, Vec::new());
        assert!(configs.is_empty());
    }

    #[test]
    fn existing_installs_gain_the_local_agent() {
        let saved = Persisted {
            configs: vec![ws_seed()],
            prefs: Prefs::default(),
            ..Default::default()
        };
        let (configs, prefs, first_run) = startup_state(Some(saved), vec![local_seed()]);
        assert_eq!(ids(&configs), ["local-qmtcode", "ws-host:1234"]);
        assert!(!first_run);
        assert!(prefs.dismissed_seeds.is_empty());
    }

    #[test]
    fn older_state_files_load_without_dismissals() {
        // Written before dismissals existed.
        let text = r#"{"configs":[],"prefs":{"dark":true}}"#;
        let saved: Persisted = serde_json::from_str(text).unwrap();
        assert!(saved.prefs.dismissed_seeds.is_empty());
        let (configs, ..) = startup_state(Some(saved), vec![local_seed()]);
        assert_eq!(ids(&configs), ["local-qmtcode"], "nothing is dismissed");
    }

    fn load(text: &str) -> Persisted {
        serde_json::from_str(text).expect("state loads")
    }

    /// The preferences the next start would read after `prefs` was saved.
    fn reload(prefs: &Prefs) -> Prefs {
        let text = serde_json::to_string(&Persisted {
            configs: Vec::new(),
            prefs: prefs.clone(),
            ..Default::default()
        })
        .expect("state saves");
        startup_state(Some(load(&text)), Vec::new()).1
    }

    #[test]
    fn older_preferences_load_without_theme_keys() {
        let saved = load(r#"{"configs":[],"prefs":{"dark":false,"cwd":"/w","accent":"blue"}}"#);
        assert_eq!(saved.prefs.dark, Some(false));
        assert_eq!(saved.prefs.cwd, "/w");
        assert_eq!(saved.prefs.theme_id(true), crate::theme::ThemeId::QMT_DARK);
        assert_eq!(
            saved.prefs.theme_id(false),
            crate::theme::ThemeId::QMT_LIGHT
        );
        let (_, prefs, _) = startup_state(Some(saved), Vec::new());
        assert_eq!(prefs.accent, "blue", "a non-orange accent is kept");
        assert_eq!(prefs.accent_choice().id(), "blue");
    }

    #[test]
    fn font_preferences_default_to_none_and_roundtrip() {
        let saved = load(r#"{"configs":[],"prefs":{"dark":true}}"#);
        assert_eq!(saved.prefs.fonts(), crate::theme::FontPrefs::default());
        let prefs = Prefs {
            ui_font_family: Some("Inter".into()),
            ui_font_size: Some(17.5),
            mono_font_family: Some("JetBrains Mono".into()),
            mono_font_size: Some(14.),
            ..Prefs::default()
        };
        let back = reload(&prefs);
        assert_eq!(back.ui_font_family.as_deref(), Some("Inter"));
        assert_eq!(back.ui_font_size, Some(17.5));
        assert_eq!(back.mono_font_family.as_deref(), Some("JetBrains Mono"));
        assert_eq!(back.mono_font_size, Some(14.));
        assert_eq!(back.fonts(), prefs.fonts());
        // Unset stays unset (`None` is written as null).
        assert_eq!(
            reload(&Prefs::default()).fonts(),
            crate::theme::FontPrefs::default()
        );
    }

    #[test]
    fn malformed_font_preferences_read_as_unset_and_keep_the_rest() {
        let saved = load(
            r#"{"configs":[],"prefs":{"cwd":"/w","accent":"blue",
                "ui_font_family":42,"ui_font_size":"big",
                "mono_font_family":["x"],"mono_font_size":{"a":1}}}"#,
        );
        assert_eq!(saved.prefs.fonts(), crate::theme::FontPrefs::default());
        assert_eq!(saved.prefs.cwd, "/w");
        assert_eq!(saved.prefs.accent, "blue");
        // Blank names and null are unset too; numbers of any form read.
        let saved = load(
            r#"{"configs":[],"prefs":{"ui_font_family":"  ","ui_font_size":null,
                "mono_font_family":null,"mono_font_size":13}}"#,
        );
        assert_eq!(saved.prefs.ui_font_family, None);
        assert_eq!(saved.prefs.ui_font_size, None);
        assert_eq!(saved.prefs.mono_font_family, None);
        assert_eq!(saved.prefs.mono_font_size, Some(13.));
        // Reset app data clears the choices.
        assert_eq!(Prefs::default().fonts(), crate::theme::FontPrefs::default());
    }

    #[test]
    fn legacy_orange_accent_becomes_the_theme_accent() {
        let saved = load(r#"{"configs":[],"prefs":{"accent":"orange"}}"#);
        assert_eq!(saved.prefs.appearance_version, AppearanceVersion::legacy());
        let (_, prefs, _) = startup_state(Some(saved), Vec::new());
        assert_eq!(prefs.accent, "");
        assert_eq!(prefs.appearance_version, AppearanceVersion::CURRENT);
        assert_eq!(prefs.accent_choice(), crate::theme::Accent::Theme);
    }

    #[test]
    fn orange_picked_after_the_upgrade_is_kept() {
        let (_, mut prefs, _) = startup_state(None, Vec::new());
        prefs.accent = "orange".into();
        assert_eq!(reload(&prefs).accent, "orange");
        assert_eq!(reload(&reload(&prefs)).accent, "orange");
    }

    #[gpui_kit::test]
    fn orange_survives_reset_app_data(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let store = cx.new(|_| {
            let mut store = automations::schedule_ui_fixture();
            store.prefs.accent = "teal".into();
            store
        });
        cx.update(|cx| store.update(cx, |s, cx| s.reset_with_seeds(vec![local_seed()], cx)));
        let prefs = cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.update_prefs(|p| p.accent = "orange".into(), cx);
                s.prefs.clone()
            })
        });
        assert_eq!(prefs.appearance_version, AppearanceVersion::CURRENT);
        assert_eq!(reload(&prefs).accent, "orange");
    }

    #[test]
    fn invalid_version_does_not_rewrite_the_accent() {
        let saved =
            load(r#"{"configs":[],"prefs":{"accent":"orange","appearance_version":"two"}}"#);
        let (_, prefs, _) = startup_state(Some(saved), Vec::new());
        assert_eq!(prefs.accent, "orange");
        assert_eq!(prefs.appearance_version, AppearanceVersion::CURRENT);
    }

    #[test]
    fn a_fresh_install_has_not_chosen_usage_data_yet() {
        let (_, prefs, first_run) = startup_state(None, Vec::new());
        assert!(first_run);
        assert_eq!(prefs.telemetry, None, "nothing is shared before the page");
    }

    #[test]
    fn state_from_before_the_usage_data_choice_is_on() {
        let saved = load(r#"{"configs":[],"prefs":{}}"#);
        let (_, prefs, first_run) = startup_state(Some(saved), Vec::new());
        assert!(!first_run);
        assert_eq!(prefs.telemetry, Some(true));
    }

    #[test]
    fn a_saved_usage_data_choice_is_kept() {
        for choice in [true, false] {
            let saved = load(&format!(
                r#"{{"configs":[],"prefs":{{"telemetry":{choice}}}}}"#
            ));
            let (_, prefs, _) = startup_state(Some(saved), Vec::new());
            assert_eq!(prefs.telemetry, Some(choice));
        }
    }

    #[test]
    fn fresh_install_is_current() {
        let (_, prefs, first_run) = startup_state(None, Vec::new());
        assert!(first_run);
        assert_eq!(prefs.appearance_version, AppearanceVersion::CURRENT);
        assert_eq!(prefs.accent, "");
    }

    #[test]
    fn non_string_theme_value_is_unset() {
        let text = serde_json::json!({
            "configs": [local_seed()],
            "prefs": { "theme_light": 7, "theme_dark": "tokyo-night", "cwd": "/w" },
        })
        .to_string();
        let saved = load(&text);
        assert_eq!(saved.prefs.theme_light, "");
        assert_eq!(saved.prefs.theme_dark, "tokyo-night");
        assert_eq!(saved.prefs.cwd, "/w");
        assert_eq!(saved.configs.len(), 1, "agents still load");
    }

    #[test]
    fn unknown_theme_id_is_kept() {
        let saved = load(
            r#"{"configs":[],"prefs":{"theme_dark":"removed-theme","theme_light":"tokyo-night"}}"#,
        );
        let (_, prefs, _) = startup_state(Some(saved), Vec::new());
        // Resolved to the built-in themes, saved as it was.
        assert_eq!(prefs.theme_id(true), crate::theme::ThemeId::QMT_DARK);
        assert_eq!(prefs.theme_id(false), crate::theme::ThemeId::QMT_LIGHT);
        let again = reload(&prefs);
        assert_eq!(again.theme_dark, "removed-theme");
        assert_eq!(again.theme_light, "tokyo-night");
    }

    #[gpui_kit::test]
    fn deleted_local_agent_does_not_return(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let store = cx.new(|_| {
            let mut store = automations::schedule_ui_fixture();
            store.configs = vec![local_seed()];
            store
        });
        cx.update(|cx| store.update(cx, |s, cx| s.delete_config(LOCAL_QMTCODE_ID, cx)));
        // What the next start reads back.
        let saved = cx.update(|cx| {
            let s = store.read(cx);
            Persisted {
                configs: s.configs.clone(),
                prefs: s.prefs.clone(),
                ..Default::default()
            }
        });
        assert_eq!(saved.prefs.dismissed_seeds, ["local-qmtcode"]);
        let json = serde_json::to_string(&saved).unwrap();
        let reloaded: Persisted = serde_json::from_str(&json).unwrap();
        let (configs, ..) = startup_state(Some(reloaded), vec![local_seed()]);
        assert!(
            ids(&configs).is_empty(),
            "still deleted: {:?}",
            ids(&configs)
        );
    }

    #[gpui_kit::test]
    fn reset_app_data_restores_the_local_agent(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let store = cx.new(|_| {
            let mut store = automations::schedule_ui_fixture();
            store.configs = Vec::new();
            store.prefs.dismissed_seeds = vec!["local-qmtcode".into()];
            store.prefs.telemetry = Some(true);
            store
        });
        cx.update(|cx| store.update(cx, |s, cx| s.reset_with_seeds(vec![local_seed()], cx)));
        cx.update(|cx| {
            let s = store.read(cx);
            // Starts over like a fresh install: asked about usage data again.
            assert_eq!(s.prefs.telemetry, None);
            assert!(s.prefs.dismissed_seeds.is_empty());
            assert_eq!(ids(&s.configs), ["local-qmtcode"]);
        });
    }

    #[gpui_kit::test]
    fn requested_agent_returns_after_deletion(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let store = cx.new(|_| {
            let mut store = automations::schedule_ui_fixture();
            store.configs = vec![ws_seed()];
            store
        });
        cx.update(|cx| store.update(cx, |s, cx| s.delete_config("ws-host:1234", cx)));
        let saved = cx.update(|cx| {
            let s = store.read(cx);
            assert!(s.configs.is_empty());
            Persisted {
                configs: s.configs.clone(),
                prefs: s.prefs.clone(),
                ..Default::default()
            }
        });
        assert!(saved.prefs.dismissed_seeds.is_empty(), "not dismissible");
        // The next start passes `--agent host:1234` again.
        let (configs, ..) = startup_state(Some(saved), vec![ws_seed()]);
        assert_eq!(ids(&configs), ["ws-host:1234"]);
    }
}
