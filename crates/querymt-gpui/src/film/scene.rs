//! Scene files: a clip as data (OpenSpec change `add-gpui-film-scenes`,
//! design D2). TOML in, a validated and timed list of steps out.

use serde::Deserialize;
use serde_json::Value;

pub(super) const DEFAULT_FPS: u32 = 30;
pub(super) const DEFAULT_TYPE_CPS: f64 = 18.0;
pub(super) const DEFAULT_STREAM_WPS: f64 = 9.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Theme {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum PanelMode {
    /// The panel is its own alpha track (`panel.webm`).
    Track,
    /// The panel is drawn over the main window into `main.mp4`.
    Composite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum WorldKind {
    #[default]
    Fixture,
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum WindowName {
    #[default]
    Main,
    Panel,
}

impl WindowName {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            WindowName::Main => "main",
            WindowName::Panel => "panel",
        }
    }
}

/// Where the panel sits in the main canvas (composite mode, and a hint for
/// the video tool): `x` is the centre as a fraction of the width, `bottom`
/// the gap under the panel as a fraction of the height.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Anchor {
    #[serde(default = "half")]
    pub x: f64,
    #[serde(default = "default_bottom")]
    pub bottom: f64,
}

fn half() -> f64 {
    0.5
}

fn default_bottom() -> f64 {
    0.15
}

impl Default for Anchor {
    fn default() -> Self {
        Anchor {
            x: half(),
            bottom: default_bottom(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ModelCfg {
    pub id: String,
    pub label: String,
    pub provider: String,
    /// The mesh peer the model runs on (its node id), when it is not this machine's.
    #[serde(default)]
    pub node_id: Option<String>,
    /// That peer's name, as the picker's group heading shows it.
    #[serde(default)]
    pub node: Option<String>,
    /// `recipe` for a recipe row; the agent's `source` field.
    #[serde(default)]
    pub source: Option<String>,
    /// The `recipe` object of a recipe row, as the agent lists it.
    #[serde(default)]
    pub recipe: Option<Value>,
    /// Any other field of the agent's model entry, merged in as written.
    #[serde(default)]
    pub extra: Option<Value>,
    /// The context window in tokens, as `_querymt/modelInfo` reports it; the picker shows it
    /// as `1M` or `200K`. Left out, the picker shows `UNK`, which is right for a local
    /// model (llama.cpp does not know its window ahead of loading).
    #[serde(default)]
    pub context: Option<u64>,
}

/// What the agent's `querymt/capabilities` says, besides what a mesh adds.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CapabilitiesCfg {
    #[serde(default)]
    pub methods: Vec<String>,
    /// `features`, merged key by key.
    #[serde(default)]
    pub features: Option<Value>,
}

/// The MCP servers the user has saved in the app (their secrets go to the mock
/// credential store, so nothing touches the machine's keychain).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct McpCfg {
    #[serde(default)]
    pub servers: Vec<McpServerCfg>,
}

/// A saved stdio server.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct McpServerCfg {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}

/// One scripted answer of the fixture agent, for the requests of `method` (with or
/// without the leading `_`). The first reply whose `when` matches the request's
/// params (every key it names is equal) and that has `times` left answers.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReplyCfg {
    pub method: String,
    /// A subset of the request's `params`.
    #[serde(default)]
    pub when: Option<Value>,
    /// Only once the agent has answered a request of this method (the model list
    /// after `recipes/add`).
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default = "empty_object")]
    pub result: Value,
    /// Answer with this error message instead.
    #[serde(default)]
    pub error: Option<String>,
    /// Seconds the answer is held back (a download that takes a while).
    #[serde(default)]
    pub delay: f64,
    /// How many requests this reply answers; omitted: all of them.
    #[serde(default)]
    pub times: Option<u32>,
    /// A notification sent once per frame while the answer is held back.
    #[serde(default)]
    pub progress: Option<ProgressCfg>,
}

fn empty_object() -> Value {
    serde_json::json!({})
}

/// The notification of a held-back answer: `params`, with `field` rising from 0 to
/// `total` over the delay (a download's `bytes_done`).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProgressCfg {
    pub method: String,
    #[serde(default = "empty_object")]
    pub params: Value,
    pub field: String,
    pub total: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionCfg {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub updated: String,
    #[serde(default = "idle")]
    pub phase: String,
    /// The session's todo list, as the session list reports it: the quick panel's list
    /// draws it as a progress bar on a running session.
    #[serde(default)]
    pub plan: Vec<PlanEntryCfg>,
    /// What `session/load` replays when the app opens this session (the quick panel's
    /// Cmd+1..8, a click in the sidebar): earlier turns, oldest first.
    #[serde(default)]
    pub history: Vec<TurnCfg>,
    /// The model the session runs on (a model's `id`), as the load answers it: the panel's
    /// header and the composer show it.
    #[serde(default)]
    pub model: Option<String>,
    /// The mesh peer that owns the session (a remote session): the app lists it
    /// with that machine's name.
    #[serde(default)]
    pub node: Option<SessionNodeCfg>,
    /// Seconds into the clip at which the agent starts listing the session
    /// (another client started it). Omitted: listed from the first frame.
    #[serde(default)]
    pub appears: Option<f64>,
    /// Seconds into the clip at which the session goes idle. Until then it is at
    /// work: its `phase`, or `model` when that is left at `idle`.
    #[serde(default)]
    pub done: Option<f64>,
    /// Seconds into the clip from which the agent lists the session as archived,
    /// so it leaves the open sessions.
    #[serde(default)]
    pub archived: Option<f64>,
}

/// The machine a remote session runs on.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionNodeCfg {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
}

/// One earlier turn of a listed session.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TurnCfg {
    pub user: String,
    #[serde(default)]
    pub agent: String,
    /// A shell command the agent ran in the turn, with what it printed.
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub output: String,
    /// The turn is still running (the session's `phase` is not `idle`): its command has
    /// no result yet and its reply is only the text streamed so far.
    #[serde(default)]
    pub live: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PlanEntryCfg {
    pub content: String,
    /// `pending`, `in_progress` or `completed`.
    pub status: String,
}

impl SessionCfg {
    /// `_meta["querymt/plans"]` of the session's list entry: one `items` plan, or none.
    pub(super) fn plans_json(&self) -> serde_json::Value {
        if self.plan.is_empty() {
            return serde_json::json!([]);
        }
        serde_json::json!([{
            "type": "items",
            "planId": "querymt-todos",
            "entries": self.plan.iter().map(|e| serde_json::json!({
                "content": e.content, "priority": "medium", "status": e.status,
            })).collect::<Vec<_>>(),
        }])
    }
}

fn idle() -> String {
    "idle".into()
}

/// The session open in the main pane.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenSessionCfg {
    pub id: String,
    #[serde(default)]
    pub title: String,
}

/// A peer of the mesh the restarted bundled agent reports.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MeshNodeCfg {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub active_sessions: u64,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default = "default_node_transport")]
    pub transport: String,
}

fn default_node_transport() -> String {
    "iroh".into()
}

/// What the bundled agent reports once it runs with `--mesh`: its own mesh
/// identity and the peers it found.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MeshCfg {
    #[serde(default)]
    pub hostname: Option<String>,
    #[serde(default)]
    pub peer_id: Option<String>,
    #[serde(default = "default_node_transport")]
    pub transport: String,
    #[serde(default)]
    pub relays: Vec<String>,
    #[serde(default)]
    pub nodes: Vec<MeshNodeCfg>,
    /// Seconds the restarted process takes to answer `initialize`: how long
    /// the page shows "Turning mesh on…".
    #[serde(default = "default_restart_delay")]
    pub restart_delay: f64,
    /// An invite this agent can preview and join. With it, `nodes` are
    /// reported only after the join; without, always.
    #[serde(default)]
    pub invite: Option<MeshInviteCfg>,
    /// Invites the agent lists as usable.
    #[serde(default)]
    pub invites: Vec<ListedInviteCfg>,
    /// The link `createInvite` answers with.
    #[serde(default)]
    pub created_url: Option<String>,
    /// The agent manages what each peer may use (mesh access v1), with these
    /// providers to choose from.
    #[serde(default)]
    pub share: Option<MeshShareCfg>,
    /// Meshes this machine already joined (`scopes` of the status). With
    /// any, or with an `invite`, the agent advertises `querymt/mesh/leave`
    /// and answers it.
    #[serde(default)]
    pub joined: Vec<JoinedMeshCfg>,
}

/// A mesh this machine joined, as the status lists it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct JoinedMeshCfg {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
}

/// What an agent with mesh access offers to share.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MeshShareCfg {
    pub providers: Vec<ShareProviderCfg>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ShareProviderCfg {
    pub id: String,
    pub models: Vec<String>,
}

/// What an invite link opens, as the agent answers its preview and join.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MeshInviteCfg {
    pub mesh_name: Option<String>,
    /// The inviting peer's ID.
    pub inviter: String,
    /// Seconds until the invite expires.
    #[serde(default = "default_invite_ttl")]
    pub expires_in: f64,
    /// Seconds the inviter takes to answer a join.
    #[serde(default = "default_join_delay")]
    pub join_delay: f64,
    /// Fail the join with this message instead.
    #[serde(default)]
    pub join_error: Option<String>,
}

fn default_invite_ttl() -> f64 {
    86_460.0
}

fn default_join_delay() -> f64 {
    1.5
}

/// A usable invite in the agent's list.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListedInviteCfg {
    pub id: String,
    pub mesh_name: Option<String>,
    #[serde(default = "default_invite_ttl")]
    pub expires_in: f64,
    #[serde(default = "one")]
    pub max_uses: u64,
}

fn one() -> u64 {
    1
}

fn default_restart_delay() -> f64 {
    1.5
}

/// The page the window opens on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum PageName {
    Start,
    Sessions,
    Agents,
    Mesh,
    Settings,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorldCfg {
    /// The page the window shows first; with `session`, the session is
    /// still open (a restart then asks first), just not shown. Omitted: the
    /// session when there is one, else Start.
    pub page: Option<PageName>,
    /// Fixture only: the agent is the bundled local `qmtcode`, started with
    /// this command line (`qmtcode --acp`). Turning mesh on from the Mesh
    /// page rewrites it and restarts the agent, which reconnects to a
    /// scripted one instead of a process.
    pub process: Option<String>,
    /// What the agent reports after a restart with `--mesh`; needs `process`.
    pub mesh: Option<MeshCfg>,
    #[serde(default)]
    pub kind: WorldKind,
    /// `kind = "agent"` only; `$QMT_FILM_AGENT` overrides.
    pub address: Option<String>,
    pub agent_title: Option<String>,
    pub cwd: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub models: Vec<ModelCfg>,
    #[serde(default)]
    pub sessions: Vec<SessionCfg>,
    /// Omitted: the Start page.
    pub session: Option<OpenSessionCfg>,
    /// Text on the clipboard when the clip starts (an invite link to join).
    pub clipboard: Option<String>,
    /// Fixture only: methods and features the agent advertises (recipes, MCP...).
    pub capabilities: Option<CapabilitiesCfg>,
    /// Fixture only: answers to requests the fixture agent knows nothing about.
    #[serde(default)]
    pub reply: Vec<ReplyCfg>,
    /// Fixture only: the user's saved MCP servers.
    pub mcp: Option<McpCfg>,
    /// What `session/new` answers: a session id other than the open one, so a chat the
    /// scene starts (the quick panel's) is not the chat already open in the window.
    pub new_session: Option<String>,
}

/// Something to point at: an element id, a driver selector, or a point in logical window
/// pixels.
///
/// A string that starts with `id:`, `label:` or `role:` is a selector in the grammar of
/// GPUI Kit's driver (`label:Save`, `role:text-input within=model-picker`, `nth=1`), found
/// by [`gpui_kit::driver::Session`] the way a person driving the app finds it. Any other
/// string is an element id (`name|key` for a keyed one), looked up exactly.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(from = "RawTarget")]
pub(super) enum Target {
    Id(String),
    Selector(String),
    Point { point: [f32; 2] },
}

/// What a scene file holds for a [`Target`], before telling an id from a selector.
#[derive(Deserialize)]
#[serde(untagged)]
enum RawTarget {
    Name(String),
    Point {
        #[serde(rename = "at")]
        point: [f32; 2],
    },
}

impl From<RawTarget> for Target {
    fn from(raw: RawTarget) -> Self {
        match raw {
            RawTarget::Name(name) if is_selector(&name) => Target::Selector(name),
            RawTarget::Name(name) => Target::Id(name),
            RawTarget::Point { point } => Target::Point { point },
        }
    }
}

/// Does `text` open with a driver selector term (`id:`, `label:` or `role:`)? Element ids
/// may hold a colon (a model's key does), so only these three prefixes count.
fn is_selector(text: &str) -> bool {
    ["id:", "label:", "role:"]
        .iter()
        .any(|term| text.trim_start().starts_with(term))
}

impl Target {
    /// How the timing file names the target.
    pub(super) fn label(&self) -> String {
        match self {
            Target::Id(name) | Target::Selector(name) => name.clone(),
            Target::Point { point } => format!("at[{},{}]", point[0], point[1]),
        }
    }
}

/// A drag of the left button, as selecting text takes.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DragSpec {
    pub from: Target,
    pub to: Target,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScrollSpec {
    pub target: Target,
    #[serde(default)]
    pub dx: f32,
    #[serde(default)]
    pub dy: f32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ToolCall {
    pub id: String,
    pub title: String,
    #[serde(default = "other_kind")]
    pub kind: String,
    #[serde(default = "in_progress")]
    pub status: String,
    pub content: Option<String>,
}

fn other_kind() -> String {
    "other".into()
}

fn in_progress() -> String {
    "in_progress".into()
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NotifySpec {
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MarkSpec {
    pub name: String,
    pub target: Target,
}

/// One `[[step]]` as written. Exactly one action key is allowed.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawStep {
    pub at: Option<f64>,
    pub after: Option<f64>,
    pub caption: Option<String>,
    pub window: Option<WindowName>,
    /// `false` on a `click`: the cursor goes there and clicks, but the
    /// composition does not zoom to it (a click that only navigates).
    pub zoom: Option<bool>,
    /// `true` on a `click`: Alt (Option) is held.
    pub alt: Option<bool>,

    pub wait: Option<f64>,
    #[serde(rename = "type")]
    pub type_text: Option<String>,
    /// Where `type` goes, when it is not the composer: an element id. The cursor
    /// and the camera follow it.
    pub into: Option<Target>,
    pub cps: Option<f64>,
    pub press: Option<String>,
    pub click: Option<Target>,
    pub hover: Option<Target>,
    /// Press the left button at `from`, move to `to` and release it there.
    pub drag: Option<DragSpec>,
    /// Press and release the right button (the text menu).
    pub right_click: Option<Target>,
    pub scroll: Option<ScrollSpec>,
    pub quick_open: Option<bool>,
    pub quick_close: Option<bool>,
    pub stream: Option<String>,
    pub wps: Option<f64>,
    pub tool_call: Option<ToolCall>,
    pub state: Option<String>,
    pub end_turn: Option<String>,
    pub notify: Option<NotifySpec>,
    pub mark: Option<MarkSpec>,
    pub end: Option<bool>,
}

/// The file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Scene {
    pub version: u32,
    pub name: String,
    #[serde(default = "default_fps")]
    pub fps: u32,
    #[serde(default = "default_size")]
    pub size: [u32; 2],
    #[serde(default = "default_theme")]
    pub theme: Theme,
    /// Key of a bundled colour theme of the scene's appearance (`tokyo-night`);
    /// empty: the QueryMT theme.
    #[serde(default)]
    pub color_theme: String,
    /// Accent preset id; empty: the colour theme's own accent.
    #[serde(default = "default_accent")]
    pub accent: String,
    #[serde(default = "default_panel")]
    pub panel: PanelMode,
    #[serde(default)]
    pub anchor: Anchor,
    #[serde(default)]
    pub stills: Vec<u64>,
    #[serde(default)]
    pub world: WorldCfg,
    #[serde(default)]
    pub step: Vec<RawStep>,
}

impl Scene {
    /// What the clip is painted with: the colour theme of the scene's
    /// appearance (the QueryMT theme when none is named) and its accent.
    pub(super) fn appearance(&self) -> crate::theme::Appearance {
        crate::theme::Appearance {
            theme: crate::theme::ThemeId::resolve(&self.color_theme, self.theme == Theme::Dark),
            accent: crate::theme::Accent::parse(&self.accent),
        }
    }
}

fn default_fps() -> u32 {
    DEFAULT_FPS
}

fn default_size() -> [u32; 2] {
    [1280, 800]
}

fn default_theme() -> Theme {
    Theme::Dark
}

fn default_accent() -> String {
    String::new()
}

fn default_panel() -> PanelMode {
    PanelMode::Track
}

/// What a step does.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Action {
    Wait,
    Type { text: String, into: Option<Target> },
    Press(String),
    Click(Target),
    Hover(Target),
    Drag(DragSpec),
    RightClick(Target),
    Scroll(ScrollSpec),
    QuickOpen,
    QuickClose,
    Stream { text: String },
    ToolCall(ToolCall),
    State(String),
    EndTurn(String),
    Notify(NotifySpec),
    Mark(MarkSpec),
    End,
}

impl Action {
    /// Steps that talk to the (fake) agent.
    fn is_agent(&self) -> bool {
        matches!(
            self,
            Action::Stream { .. }
                | Action::ToolCall(_)
                | Action::State(_)
                | Action::EndTurn(_)
                | Action::Notify(_)
        )
    }
}

/// A step with its times resolved.
#[derive(Debug, Clone)]
pub(super) struct Step {
    pub action: Action,
    pub window: WindowName,
    pub caption: Option<String>,
    /// Whether a click is zoomed to (`true` unless the step says `zoom = false`).
    pub zoom: bool,
    /// Whether a click holds Alt (Option) (`alt = true`).
    pub alt: bool,
    /// Seconds from the start.
    pub start: f64,
    /// Seconds from the start, when a `wait`, `type` or `stream` ends.
    pub end: f64,
    /// The frame the step starts in.
    pub frame: u64,
    /// How many frames a `type` or `stream` is spread over (at least 1);
    /// 0 for instantaneous steps.
    pub frames: u64,
}

/// A validated scene.
#[derive(Debug, Clone)]
pub(super) struct Resolved {
    pub scene: Scene,
    pub steps: Vec<Step>,
    /// The agent address of a seeded world.
    pub address: Option<String>,
    /// Frames in the clip: the `end` step's frame.
    pub frames: u64,
}

impl Resolved {
    pub(super) fn uses_panel(&self) -> bool {
        self.steps.iter().any(|s| {
            s.window == WindowName::Panel
                || matches!(s.action, Action::QuickOpen | Action::QuickClose)
        })
    }
}

/// Seconds to frames, rounded.
pub(super) fn to_frame(seconds: f64, fps: u32) -> u64 {
    (seconds * f64::from(fps)).round().max(0.0) as u64
}

/// `tokens` spread over `frames` frames, one chunk per frame (empty chunks
/// are frames without input). Every token is in some chunk, in order.
pub(super) fn distribute<S: AsRef<str>>(tokens: &[S], frames: u64) -> Vec<String> {
    let frames = frames.max(1) as usize;
    let mut chunks = vec![String::new(); frames];
    for (i, token) in tokens.iter().enumerate() {
        chunks[i * frames / tokens.len()].push_str(token.as_ref());
    }
    chunks
}

/// Words of `text`, as the speed `wps` counts them.
fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

/// The chunks of a `type` step, per frame.
pub(super) fn type_chunks(text: &str, frames: u64) -> Vec<String> {
    let chars: Vec<String> = text.chars().map(String::from).collect();
    distribute(&chars, frames)
}

/// The chunks of a `stream` step, per frame: whitespace-terminated tokens,
/// so a reply is never cut mid-word.
pub(super) fn stream_chunks(text: &str, frames: u64) -> Vec<String> {
    let tokens: Vec<&str> = text.split_inclusive(char::is_whitespace).collect();
    distribute(&tokens, frames)
}

/// Parse and validate a scene. `agent_env` is `$QMT_FILM_AGENT`. Errors name
/// the step index and the key.
pub(super) fn parse(text: &str, agent_env: Option<&str>) -> Result<Resolved, String> {
    let scene: Scene = toml::from_str(text).map_err(|e| format!("scene file: {e}"))?;
    resolve(scene, agent_env)
}

fn step_err(index: usize, key: &str, message: impl std::fmt::Display) -> String {
    format!("step {index}: `{key}`: {message}")
}

fn action_of(index: usize, raw: &RawStep) -> Result<(&'static str, Action, f64), String> {
    let mut found: Vec<(&'static str, Action, f64)> = Vec::new();
    let positive = |key: &str, v: f64| {
        if v.is_finite() && v > 0.0 {
            Ok(v)
        } else {
            Err(step_err(index, key, "must be greater than 0"))
        }
    };
    let truthy = |key: &str, v: bool| {
        if v {
            Ok(())
        } else {
            Err(step_err(index, key, "must be true"))
        }
    };
    if let Some(v) = raw.wait {
        if !v.is_finite() || v < 0.0 {
            return Err(step_err(index, "wait", "must be 0 or more seconds"));
        }
        found.push(("wait", Action::Wait, v));
    }
    if let Some(text) = &raw.type_text {
        let cps = positive("cps", raw.cps.unwrap_or(DEFAULT_TYPE_CPS))?;
        let secs = text.chars().count() as f64 / cps;
        found.push((
            "type",
            Action::Type {
                text: text.clone(),
                into: raw.into.clone(),
            },
            secs,
        ));
    } else if raw.cps.is_some() {
        return Err(step_err(index, "cps", "only goes with `type`"));
    } else if raw.into.is_some() {
        return Err(step_err(index, "into", "only goes with `type`"));
    }
    if let Some(key) = &raw.press {
        found.push(("press", Action::Press(key.clone()), 0.0));
    }
    if let Some(t) = &raw.click {
        found.push(("click", Action::Click(t.clone()), 0.0));
    }
    if let Some(t) = &raw.hover {
        found.push(("hover", Action::Hover(t.clone()), 0.0));
    }
    if let Some(d) = &raw.drag {
        found.push(("drag", Action::Drag(d.clone()), 0.0));
    }
    if let Some(t) = &raw.right_click {
        found.push(("right_click", Action::RightClick(t.clone()), 0.0));
    }
    if let Some(s) = &raw.scroll {
        found.push(("scroll", Action::Scroll(s.clone()), 0.0));
    }
    if let Some(v) = raw.quick_open {
        truthy("quick_open", v)?;
        found.push(("quick_open", Action::QuickOpen, 0.0));
    }
    if let Some(v) = raw.quick_close {
        truthy("quick_close", v)?;
        found.push(("quick_close", Action::QuickClose, 0.0));
    }
    if let Some(text) = &raw.stream {
        let wps = positive("wps", raw.wps.unwrap_or(DEFAULT_STREAM_WPS))?;
        let secs = word_count(text) as f64 / wps;
        found.push(("stream", Action::Stream { text: text.clone() }, secs));
    } else if raw.wps.is_some() {
        return Err(step_err(index, "wps", "only goes with `stream`"));
    }
    if let Some(t) = &raw.tool_call {
        found.push(("tool_call", Action::ToolCall(t.clone()), 0.0));
    }
    if let Some(s) = &raw.state {
        if s != "running" && s != "idle" {
            return Err(step_err(index, "state", "must be \"running\" or \"idle\""));
        }
        found.push(("state", Action::State(s.clone()), 0.0));
    }
    if let Some(s) = &raw.end_turn {
        found.push(("end_turn", Action::EndTurn(s.clone()), 0.0));
    }
    if let Some(n) = &raw.notify {
        found.push(("notify", Action::Notify(n.clone()), 0.0));
    }
    if let Some(m) = &raw.mark {
        found.push(("mark", Action::Mark(m.clone()), 0.0));
    }
    if let Some(v) = raw.end {
        truthy("end", v)?;
        found.push(("end", Action::End, 0.0));
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(step_err(index, "action", "the step has no action")),
        _ => {
            let keys: Vec<&str> = found.iter().map(|(k, _, _)| *k).collect();
            Err(step_err(
                index,
                keys[1],
                format!("only one action per step, but also has `{}`", keys[0]),
            ))
        }
    }
}

/// The times of a listed session are seconds of the clip, in the order the
/// session lives through them: it appears, finishes, is archived.
fn check_session_times(session: &SessionCfg, kind: WorldKind) -> Result<(), String> {
    let err = |key: &str, message: &str| {
        Err(format!(
            "world: session `{}`: `{key}`: {message}",
            session.id
        ))
    };
    let times = [
        ("appears", session.appears),
        ("done", session.done),
        ("archived", session.archived),
    ];
    let mut before: Option<(&str, f64)> = None;
    for (key, time) in times {
        let Some(time) = time else { continue };
        if kind == WorldKind::Agent {
            return err(
                key,
                "a seeded world (`kind = \"agent\"`) lists its own sessions",
            );
        }
        if !time.is_finite() || time < 0.0 {
            return err(key, "must be 0 or more seconds");
        }
        if let Some((earlier, at)) = before
            && time < at
        {
            return err(key, &format!("is before `{earlier}`"));
        }
        before = Some((key, time));
    }
    if session.node.as_ref().is_some_and(|n| n.id.is_empty()) {
        return err("node", "`id` is empty");
    }
    Ok(())
}

fn resolve(scene: Scene, agent_env: Option<&str>) -> Result<Resolved, String> {
    if scene.version != 1 {
        return Err(format!(
            "scene file: `version` is {}, only 1 is supported",
            scene.version
        ));
    }
    if scene.name.is_empty()
        || !scene
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("scene file: `name` must be a file stem (letters, digits, - and _)".into());
    }
    if scene.fps == 0 {
        return Err("scene file: `fps` must be greater than 0".into());
    }
    if scene.size[0] == 0 || scene.size[1] == 0 {
        return Err("scene file: `size` must be greater than 0".into());
    }
    let address = match scene.world.kind {
        WorldKind::Agent => Some(
            agent_env
                .map(str::to_owned)
                .or_else(|| scene.world.address.clone())
                .ok_or("world: `kind = \"agent\"` needs `address` or $QMT_FILM_AGENT")?,
        ),
        WorldKind::Fixture => None,
    };
    if scene.world.mesh.is_some() && scene.world.process.is_none() {
        return Err("world: `mesh` needs `process` (the agent that restarts)".into());
    }
    if scene.world.process.is_some() && scene.world.kind == WorldKind::Agent {
        return Err("world: `process` only goes with `kind = \"fixture\"`".into());
    }
    if let Some(mesh) = &scene.world.mesh
        && (!mesh.restart_delay.is_finite() || mesh.restart_delay < 0.0)
    {
        return Err("world: `mesh.restart_delay` must be 0 or more seconds".into());
    }
    for session in &scene.world.sessions {
        check_session_times(session, scene.world.kind)?;
    }
    if scene.step.is_empty() {
        return Err("scene file: there are no `[[step]]`; an `end` step is required".into());
    }

    let mut steps: Vec<Step> = Vec::with_capacity(scene.step.len());
    let mut prev_start = 0.0_f64;
    let mut prev_end = 0.0_f64;
    let mut panel_open = false;
    let last = scene.step.len() - 1;
    for (index, raw) in scene.step.iter().enumerate() {
        let (key, action, duration) = action_of(index, raw)?;
        let start = match (raw.at, raw.after) {
            (Some(_), Some(_)) => {
                return Err(step_err(index, "after", "use `at` or `after`, not both"));
            }
            (Some(at), None) => {
                if !at.is_finite() || at < 0.0 {
                    return Err(step_err(index, "at", "must be 0 or more seconds"));
                }
                at
            }
            (None, Some(after)) => {
                if !after.is_finite() || after < 0.0 {
                    return Err(step_err(index, "after", "must be 0 or more seconds"));
                }
                prev_end + after
            }
            (None, None) => return Err(step_err(index, "at", "needs `at` or `after`")),
        };
        if start + 1e-9 < prev_start {
            return Err(step_err(
                index,
                if raw.at.is_some() { "at" } else { "after" },
                format!("time {start:.3} s is before the previous step ({prev_start:.3} s)"),
            ));
        }
        if matches!(action, Action::End) != (index == last) {
            return Err(if index == last {
                step_err(index, "end", "the last step must be `end = true`")
            } else {
                step_err(index, "end", "`end` must be the last step")
            });
        }
        if raw.zoom.is_some() && !matches!(action, Action::Click(_)) {
            return Err(step_err(index, "zoom", "only goes with `click`"));
        }
        if raw.alt.is_some() && !matches!(action, Action::Click(_)) {
            return Err(step_err(index, "alt", "only goes with `click`"));
        }
        let window = raw.window.unwrap_or_default();
        match action {
            Action::QuickOpen => panel_open = true,
            Action::QuickClose => {
                if !panel_open {
                    return Err(step_err(index, key, "the panel is not open"));
                }
                panel_open = false;
            }
            _ if window == WindowName::Panel && !panel_open => {
                return Err(step_err(
                    index,
                    "window",
                    "`panel` needs an earlier `quick_open` and no `quick_close` since",
                ));
            }
            _ => {}
        }
        if scene.world.kind == WorldKind::Agent && action.is_agent() {
            return Err(step_err(
                index,
                key,
                "agent steps are refused in a seeded world (`kind = \"agent\"`)",
            ));
        }
        let end = start + duration;
        let frames = match action {
            Action::Type { .. } | Action::Stream { .. } => {
                (to_frame(end, scene.fps) - to_frame(start, scene.fps)).max(1)
            }
            _ => 0,
        };
        prev_start = start;
        prev_end = end;
        steps.push(Step {
            action,
            window,
            caption: raw.caption.clone(),
            zoom: raw.zoom.unwrap_or(true),
            alt: raw.alt.unwrap_or(false),
            start,
            end,
            frame: to_frame(start, scene.fps),
            frames,
        });
    }
    let frames = steps.last().map(|s| s.frame).unwrap_or(0);
    if frames == 0 {
        return Err(step_err(
            last,
            "end",
            "the clip must last at least one frame",
        ));
    }
    if let Some(still) = scene.stills.iter().find(|f| **f >= frames) {
        return Err(format!(
            "scene file: `stills` has frame {still}, but the clip has {frames} frames"
        ));
    }
    Ok(Resolved {
        scene,
        steps,
        address,
        frames,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"
version = 1
name = "demo"
fps = 30
stills = [0, 60]

[world]
kind = "fixture"
cwd = "/w"
models = [{ id = "a:b", label = "AB", provider = "a" }]
sessions = [{ id = "s-1", title = "One" }]
session = { id = "film", title = "Film" }

[[step]]
at = 0.3
type = "hello world"
cps = 10
caption = "Ask"

[[step]]
after = 0.2
press = "enter"

[[step]]
after = 0.5
stream = "one two three four"
wps = 4

[[step]]
after = 0.1
click = "composer-input"

[[step]]
after = 0.1
click = { at = [10, 20.5] }

[[step]]
at = 4.0
end = true
"#;

    fn err(text: &str) -> String {
        parse(text, None).expect_err("the scene must be refused")
    }

    /// `body` as the steps of an otherwise valid scene.
    fn with_steps(body: &str) -> String {
        format!("version = 1\nname = \"t\"\n{body}")
    }

    #[test]
    fn a_valid_scene_resolves_times() {
        let r = parse(VALID, None).expect("valid");
        assert_eq!(r.frames, 120);
        assert_eq!(r.steps.len(), 6);
        // `type`: 11 chars at 10 cps = 1.1 s, from 0.3 s.
        let t = &r.steps[0];
        assert_eq!((t.frame, t.frames), (9, 33));
        assert!((t.end - 1.4).abs() < 1e-9);
        assert_eq!(t.caption.as_deref(), Some("Ask"));
        // `after` counts from the end of the previous step: 1.4 + 0.2.
        assert!((r.steps[1].start - 1.6).abs() < 1e-9);
        assert_eq!(r.steps[1].frame, 48);
        // `stream`: 4 words at 4 wps = 1 s, from 2.1 s.
        let s = &r.steps[2];
        assert!((s.start - 2.1).abs() < 1e-9);
        assert_eq!((s.frame, s.frames), (63, 30));
        assert_eq!(
            r.steps[3].action,
            Action::Click(Target::Id("composer-input".into()))
        );
        assert_eq!(
            r.steps[4].action,
            Action::Click(Target::Point {
                point: [10.0, 20.5]
            })
        );
        assert_eq!(r.steps[5].action, Action::End);
        assert!(!r.uses_panel());
    }

    #[test]
    fn durations_round_to_whole_frames() {
        // 7 chars at 10 cps = 0.7 s, from 0.3 s (frame 9) to 1.0 s (frame 30).
        let r = parse(
            &with_steps(
                "[[step]]\nat = 0.3\ntype = \"abcdefg\"\ncps = 10\n[[step]]\nat = 2.0\nend = true",
            ),
            None,
        )
        .unwrap();
        let t = &r.steps[0];
        assert_eq!(t.frame, 9);
        assert_eq!(t.frames, 21);
        // Never less than one frame.
        let r = parse(
            &with_steps(
                "[[step]]\nat = 0.0\ntype = \"a\"\ncps = 1000\n[[step]]\nat = 1.0\nend = true",
            ),
            None,
        )
        .unwrap();
        assert_eq!(r.steps[0].frames, 1);
    }

    #[test]
    fn chunks_cover_the_text_in_order() {
        let chunks = type_chunks("hello", 3);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks.concat(), "hello");
        let reply = "## Title\n\nOne two\nthree";
        let chunks = stream_chunks(reply, 4);
        assert_eq!(chunks.len(), 4);
        assert_eq!(chunks.concat(), reply);
        // Cut at whitespace only.
        assert!(chunks.iter().all(|c| c.is_empty()
            || c.ends_with(char::is_whitespace)
            || reply.ends_with(c.as_str())));
        // More frames than tokens: some frames carry nothing.
        let chunks = type_chunks("ab", 10);
        assert_eq!(chunks.iter().filter(|c| !c.is_empty()).count(), 2);
        assert_eq!(chunks.concat(), "ab");
    }

    #[test]
    fn times_must_not_go_back() {
        let e = err(&with_steps(
            "[[step]]\nat = 1.0\nwait = 0.1\n[[step]]\nat = 0.5\npress = \"a\"\n[[step]]\nat = 2.0\nend = true",
        ));
        assert!(e.starts_with("step 1: `at`"), "{e}");
    }

    #[test]
    fn a_step_has_exactly_one_action() {
        let e = err(&with_steps(
            "[[step]]\nat = 0.1\npress = \"a\"\nclick = \"x\"\n[[step]]\nat = 2.0\nend = true",
        ));
        assert!(e.starts_with("step 0: `click`"), "{e}");
        let e = err(&with_steps(
            "[[step]]\nat = 0.1\ncaption = \"x\"\n[[step]]\nat = 2.0\nend = true",
        ));
        assert!(e.starts_with("step 0: `action`"), "{e}");
    }

    #[test]
    fn steps_need_a_time() {
        let e = err(&with_steps(
            "[[step]]\npress = \"a\"\n[[step]]\nat = 2.0\nend = true",
        ));
        assert!(e.starts_with("step 0: `at`"), "{e}");
        let e = err(&with_steps(
            "[[step]]\nat = 1.0\nafter = 1.0\npress = \"a\"\n[[step]]\nat = 2.0\nend = true",
        ));
        assert!(e.starts_with("step 0: `after`"), "{e}");
    }

    #[test]
    fn end_is_required_and_last() {
        let e = err(&with_steps("[[step]]\nat = 0.1\npress = \"a\""));
        assert!(e.starts_with("step 0: `end`"), "{e}");
        let e = err(&with_steps(
            "[[step]]\nat = 1.0\nend = true\n[[step]]\nat = 2.0\npress = \"a\"",
        ));
        assert!(e.starts_with("step 0: `end`"), "{e}");
        let e = err(&with_steps(""));
        assert!(e.contains("`end`"), "{e}");
    }

    #[test]
    fn a_seeded_world_needs_an_address_and_refuses_agent_steps() {
        let seeded = "[world]\nkind = \"agent\"\n";
        let end = "[[step]]\nat = 2.0\nend = true";
        let e = err(&with_steps(&format!("{seeded}\n{end}")));
        assert!(e.contains("address"), "{e}");
        // `$QMT_FILM_AGENT` is enough.
        let r = parse(&with_steps(&format!("{seeded}\n{end}")), Some("h:1")).unwrap();
        assert_eq!(r.address.as_deref(), Some("h:1"));
        // The env var wins over the file.
        let r = parse(
            &with_steps(&format!(
                "[world]\nkind = \"agent\"\naddress = \"f:2\"\n{end}"
            )),
            Some("h:1"),
        )
        .unwrap();
        assert_eq!(r.address.as_deref(), Some("h:1"));
        let e = parse(
            &with_steps(&format!(
                "[world]\nkind = \"agent\"\naddress = \"f:2\"\n[[step]]\nat = 0.1\nstream = \"hi\"\n{end}"
            )),
            None,
        )
        .expect_err("refused");
        assert!(e.starts_with("step 0: `stream`"), "{e}");
    }

    #[test]
    fn panel_steps_need_an_open_panel() {
        let end = "[[step]]\nat = 3.0\nend = true";
        let e = err(&with_steps(&format!(
            "[[step]]\nat = 0.1\nwindow = \"panel\"\ntype = \"x\"\n{end}"
        )));
        assert!(e.starts_with("step 0: `window`"), "{e}");
        let r = parse(
            &with_steps(&format!(
                "[[step]]\nat = 0.1\nquick_open = true\n[[step]]\nat = 0.2\nwindow = \"panel\"\ntype = \"x\"\n[[step]]\nat = 1.0\nquick_close = true\n{end}"
            )),
            None,
        )
        .unwrap();
        assert!(r.uses_panel());
        // After `quick_close` the panel is gone again.
        let e = err(&with_steps(&format!(
            "[[step]]\nat = 0.1\nquick_open = true\n[[step]]\nat = 0.5\nquick_close = true\n[[step]]\nat = 1.0\nwindow = \"panel\"\npress = \"a\"\n{end}"
        )));
        assert!(e.starts_with("step 2: `window`"), "{e}");
        let e = err(&with_steps(&format!(
            "[[step]]\nat = 0.5\nquick_close = true\n{end}"
        )));
        assert!(e.starts_with("step 0: `quick_close`"), "{e}");
    }

    #[test]
    fn speeds_and_unknown_keys_are_checked() {
        let end = "[[step]]\nat = 3.0\nend = true";
        let e = err(&with_steps(&format!(
            "[[step]]\nat = 0.1\ntype = \"x\"\ncps = 0\n{end}"
        )));
        assert!(e.starts_with("step 0: `cps`"), "{e}");
        let e = err(&with_steps(&format!(
            "[[step]]\nat = 0.1\npress = \"a\"\nwps = 3\n{end}"
        )));
        assert!(e.starts_with("step 0: `wps`"), "{e}");
        let e = err(&with_steps(&format!(
            "[[step]]\nat = 0.1\nprees = \"a\"\n{end}"
        )));
        assert!(e.contains("prees"), "{e}");
        let e = err(&with_steps(&format!(
            "[[step]]\nat = 0.1\nstate = \"busy\"\n{end}"
        )));
        assert!(e.starts_with("step 0: `state`"), "{e}");
    }

    #[test]
    fn settings_are_checked() {
        let end = "[[step]]\nat = 1.0\nend = true";
        let e = err(&format!("version = 2\nname = \"t\"\n{end}"));
        assert!(e.contains("version"), "{e}");
        let e = err(&format!("version = 1\nname = \"a/b\"\n{end}"));
        assert!(e.contains("name"), "{e}");
        let e = err(&format!("version = 1\nname = \"t\"\nstills = [99]\n{end}"));
        assert!(e.contains("stills"), "{e}");
        let e = err(&format!("version = 1\nname = \"t\"\nfps = 0\n{end}"));
        assert!(e.contains("fps"), "{e}");
    }

    #[test]
    fn notify_and_tool_call_parse() {
        let r = parse(
            &with_steps(
                r#"
[[step]]
at = 0.1
tool_call = { id = "t1", title = "Read src/lib.rs", kind = "read", status = "completed", content = "ok" }

[[step]]
at = 0.2
notify = { method = "session/update", params = { sessionId = "s", n = 3 } }

[[step]]
at = 0.3
mark = { name = "reply", target = "composer-input" }

[[step]]
at = 0.4
scroll = { target = "transcript", dy = -200 }

[[step]]
at = 1.0
end = true
"#,
            ),
            None,
        )
        .unwrap();
        let Action::ToolCall(t) = &r.steps[0].action else {
            panic!("tool_call");
        };
        assert_eq!((t.kind.as_str(), t.status.as_str()), ("read", "completed"));
        let Action::Notify(n) = &r.steps[1].action else {
            panic!("notify");
        };
        assert_eq!(n.params["n"], 3);
        assert!(matches!(&r.steps[2].action, Action::Mark(m) if m.name == "reply"));
        assert!(matches!(&r.steps[3].action, Action::Scroll(s) if s.dy == -200.0));
    }

    #[test]
    fn a_bundled_agent_world_is_checked() {
        let end = "[[step]]\nat = 1.0\nend = true";
        // The mesh data belongs to the agent that restarts.
        let e = err(&with_steps(&format!(
            "[world]\nmesh = {{ hostname = \"h\" }}\n{end}"
        )));
        assert!(e.contains("`mesh` needs `process`"), "{e}");
        let e = err(&with_steps(&format!(
            "[world]\nkind = \"agent\"\naddress = \"h:1\"\nprocess = \"qmtcode --acp\"\n{end}"
        )));
        assert!(e.contains("`process`"), "{e}");
        let e = err(&with_steps(&format!(
            "[world]\nprocess = \"qmtcode --acp\"\n[world.mesh]\nrestart_delay = -1\n{end}"
        )));
        assert!(e.contains("restart_delay"), "{e}");
        let e = err(&with_steps(&format!("[world]\npage = \"nowhere\"\n{end}")));
        assert!(e.contains("nowhere"), "{e}");
        let r = parse(
            &with_steps(&format!(
                "[world]\npage = \"mesh\"\nprocess = \"qmtcode --acp\"\n[world.mesh]\nnodes = [{{ id = \"a\", label = \"thor\" }}]\n{end}"
            )),
            None,
        )
        .unwrap();
        assert_eq!(r.scene.world.page, Some(PageName::Mesh));
        let mesh = r.scene.world.mesh.expect("mesh");
        assert_eq!(mesh.restart_delay, 1.5);
        assert_eq!(mesh.nodes[0].transport, "iroh");
    }

    /// The keys of the join, invite, share and leave scripts parse, with
    /// their defaults, and a typo in them is refused.
    #[test]
    fn the_mesh_join_invite_share_and_leave_keys_parse() {
        let end = "[[step]]\nat = 1.0\nend = true";
        let r = parse(
            &with_steps(&format!(
                "[world]\nclipboard = \"qmt://mesh/join/ABCDEFGH\"\nprocess = \"qmtcode --acp\"\n\
                 [world.mesh]\ncreated_url = \"qmt://mesh/join/NEWNEWNEW\"\n\
                 joined = [{{ id = \"m1\", name = \"studio\" }}]\n\
                 invites = [{{ id = \"i1\", mesh_name = \"studio.local\" }}]\n\
                 [world.mesh.invite]\nmesh_name = \"studio\"\ninviter = \"n1\"\njoin_error = \"dial failed\"\n\
                 [world.mesh.share]\nproviders = [{{ id = \"llama-cpp\", models = [\"a\", \"b\"] }}]\n{end}"
            )),
            None,
        )
        .unwrap();
        let world = r.scene.world;
        assert_eq!(world.clipboard.as_deref(), Some("qmt://mesh/join/ABCDEFGH"));
        let mesh = world.mesh.expect("mesh");
        assert_eq!(
            mesh.created_url.as_deref(),
            Some("qmt://mesh/join/NEWNEWNEW")
        );
        assert_eq!(mesh.joined[0].id, "m1");
        assert_eq!(mesh.invites[0].max_uses, 1, "a single-use default");
        assert_eq!(mesh.invites[0].expires_in, 86_460.0);
        let invite = mesh.invite.expect("invite");
        assert_eq!(invite.join_delay, 1.5);
        assert_eq!(invite.join_error.as_deref(), Some("dial failed"));
        assert_eq!(mesh.share.expect("share").providers[0].models.len(), 2);
        let e = err(&with_steps(&format!(
            "[world]\nprocess = \"qmtcode --acp\"\n[world.mesh]\njoind = []\n{end}"
        )));
        assert!(e.contains("joind"), "{e}");
    }

    #[test]
    fn a_listed_session_can_appear_finish_and_be_archived() {
        let world = |session: &str| {
            format!(
                "version = 1\nname = \"t\"\n[world]\nsessions = [{session}]\n\
                 [[step]]\nat = 2.0\nend = true"
            )
        };
        let r = parse(
            &world(
                r#"{ id = "w-1", title = "One", cwd = "/srv/wt/one", node = { id = "peer-a", label = "thor" }, appears = 1.0, done = 3.5, archived = 4.0 }"#,
            ),
            None,
        )
        .unwrap();
        let session = &r.scene.world.sessions[0];
        assert_eq!(
            (session.appears, session.done, session.archived),
            (Some(1.0), Some(3.5), Some(4.0))
        );
        assert_eq!(
            session.node,
            Some(SessionNodeCfg {
                id: "peer-a".into(),
                label: Some("thor".into()),
            })
        );

        // The times are in the order the session lives through them.
        let e = err(&world(
            r#"{ id = "w-1", title = "One", appears = 3.0, done = 2.0 }"#,
        ));
        assert!(
            e.contains("w-1") && e.contains("`done`") && e.contains("appears"),
            "{e}"
        );
        let e = err(&world(
            r#"{ id = "w-1", title = "One", done = 2.0, archived = 1.0 }"#,
        ));
        assert!(e.contains("`archived`") && e.contains("done"), "{e}");
        let e = err(&world(r#"{ id = "w-1", title = "One", appears = -1.0 }"#));
        assert!(e.contains("`appears`") && e.contains("0 or more"), "{e}");
        let e = err(&world(
            r#"{ id = "w-1", title = "One", node = { id = "" } }"#,
        ));
        assert!(e.contains("`node`"), "{e}");
        let e = err(&world(
            r#"{ id = "w-1", title = "One", node = { id = "p", host = "x" } }"#,
        ));
        assert!(e.contains("host"), "{e}");

        // A real agent lists its own sessions.
        let seeded = format!(
            "version = 1\nname = \"t\"\n[world]\nkind = \"agent\"\naddress = \"127.0.0.1:1\"\n\
             sessions = [{}]\n[[step]]\nat = 2.0\nend = true",
            r#"{ id = "w-1", title = "One", appears = 1.0 }"#
        );
        let e = err(&seeded);
        assert!(e.contains("`appears`") && e.contains("seeded"), "{e}");
    }

    #[test]
    fn a_click_can_opt_out_of_the_zoom() {
        let steps = |first: &str| {
            with_steps(&format!(
                "[[step]]\nat = 1.0\n{first}\n[[step]]\nat = 2.0\nend = true"
            ))
        };
        let r = parse(&steps("click = \"a\"\nzoom = false"), None).unwrap();
        assert!(!r.steps[0].zoom);
        let r = parse(&steps("click = \"a\""), None).unwrap();
        assert!(r.steps[0].zoom, "zoom is on unless a click says otherwise");
        let e = err(&steps("hover = \"a\"\nzoom = false"));
        assert!(e.contains("zoom") && e.contains("click"), "{e}");
    }

    /// `first` as the step before an `end` (change `add-message-quotes`).
    fn one_step(first: &str) -> String {
        with_steps(&format!(
            "[[step]]\nat = 1.0\n{first}\n[[step]]\nat = 2.0\nend = true"
        ))
    }

    #[test]
    fn a_drag_step_parses_and_validates() {
        let r = parse(
            &one_step("drag = { from = { at = [10, 20] }, to = \"composer-input\" }"),
            None,
        )
        .unwrap();
        assert_eq!(
            r.steps[0].action,
            Action::Drag(DragSpec {
                from: Target::Point { point: [10., 20.] },
                to: Target::Id("composer-input".into()),
            })
        );
        let e = err(&one_step("drag = { from = \"a\" }"));
        assert!(e.contains("to"), "{e}");
        let e = err(&one_step(
            "drag = { from = \"a\", to = \"b\" }\nclick = \"c\"",
        ));
        assert!(e.contains("only one action"), "{e}");
    }

    #[test]
    fn right_click_takes_a_target() {
        let r = parse(&one_step("right_click = { at = [5, 6] }"), None).unwrap();
        assert_eq!(
            r.steps[0].action,
            Action::RightClick(Target::Point { point: [5., 6.] })
        );
        let r = parse(&one_step("right_click = 'label:\"Quote\"'"), None).unwrap();
        assert_eq!(
            r.steps[0].action,
            Action::RightClick(Target::Selector("label:\"Quote\"".into()))
        );
    }

    #[test]
    fn alt_only_goes_with_click() {
        let r = parse(&one_step("click = \"a\"\nalt = true"), None).unwrap();
        assert!(r.steps[0].alt);
        let r = parse(&one_step("click = \"a\""), None).unwrap();
        assert!(!r.steps[0].alt, "no Alt unless a click says so");
        for other in ["hover = \"a\"", "right_click = \"a\"", "press = \"enter\""] {
            let e = err(&one_step(&format!("{other}\nalt = true")));
            assert!(e.contains("alt") && e.contains("click"), "{e}");
        }
    }

    #[test]
    fn a_target_is_an_id_a_selector_or_a_point() {
        let target = |value: &str| {
            let steps = with_steps(&format!(
                "[[step]]\nat = 1.0\nclick = {value}\n[[step]]\nat = 2.0\nend = true"
            ));
            match parse(&steps, None).unwrap().steps[0].action.clone() {
                Action::Click(target) => target,
                other => panic!("not a click: {other:?}"),
            }
        };
        assert_eq!(target("\"s-model\""), Target::Id("s-model".into()));
        // A colon in an id (a model's key has some) does not make it a selector.
        let keyed = "model-pick|querymt:model:[\"a\",\"b\"]";
        assert_eq!(
            target("'model-pick|querymt:model:[\"a\",\"b\"]'"),
            Target::Id(keyed.into())
        );
        for selector in [
            "label:docs",
            "role:text-input within=model-picker",
            "id:composer-send",
            "label:\"Save as\" nth=1",
        ] {
            assert_eq!(
                target(&format!("'{selector}'")),
                Target::Selector(selector.into())
            );
        }
        assert_eq!(
            target("{ at = [1, 2] }"),
            Target::Point { point: [1.0, 2.0] }
        );
    }

    /// Every clip under `demos/clips/` has a scene that parses and a `clip.json` that is
    /// an object, and the scene is named after its folder. The folder is read at run time,
    /// so a new clip is covered without listing it here.
    #[test]
    fn the_demo_clip_scenes_parse() {
        let clips = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../demos/clips");
        let mut seen = Vec::new();
        let mut bad = Vec::new();
        for entry in std::fs::read_dir(&clips).expect("demos/clips") {
            let dir = entry.expect("a clip folder").path();
            if !dir.is_dir() {
                continue;
            }
            let name = dir.file_name().unwrap().to_string_lossy().into_owned();
            let check = || -> Result<(), String> {
                let text = std::fs::read_to_string(dir.join("scene.toml"))
                    .map_err(|e| format!("scene.toml: {e}"))?;
                let r = parse(&text, None).map_err(|e| e.to_string())?;
                if r.scene.name != name {
                    return Err(format!("the scene is named {:?}", r.scene.name));
                }
                let vars: Value = serde_json::from_str(
                    &std::fs::read_to_string(dir.join("clip.json"))
                        .map_err(|e| format!("clip.json: {e}"))?,
                )
                .map_err(|e| format!("clip.json: {e}"))?;
                if !vars.is_object() {
                    return Err("clip.json is not an object".into());
                }
                Ok(())
            };
            if let Err(e) = check() {
                bad.push(format!("{name}: {e}"));
            }
            seen.push(name);
        }
        // Every clip is checked, so one broken scene does not hide the others.
        assert!(bad.is_empty(), "{}", bad.join("\n"));
        for expected in [
            "mesh-enable",
            "mesh-join",
            "mesh-invite",
            "mesh-share",
            "mesh-model",
            "switch-model",
            "recipe-paste",
            "recipe-pick",
            "mcp-attach",
            "team",
            "quick-chat",
            "quick-status",
            "readme-ask",
            "swarm",
            "adhoc-agents",
        ] {
            assert!(seen.iter().any(|n| n == expected), "{expected} is missing");
        }
    }

    fn scene(extra: &str) -> Scene {
        let text = format!("version = 1\nname = \"t\"\n{extra}\n");
        toml::from_str(&text).expect("scene parses")
    }

    #[test]
    fn scene_color_theme_defaults_to_built_in() {
        use crate::theme::{Accent, Palette, Preset, ThemeId};
        for (name, text) in [
            ("smoke", include_str!("../../film/scenes/smoke.toml")),
            (
                "smoke-panel",
                include_str!("../../film/scenes/smoke-panel.toml"),
            ),
        ] {
            let resolved = parse(text, None).unwrap_or_else(|e| panic!("{name}: {e}"));
            let appearance = resolved.scene.appearance();
            assert_eq!(resolved.scene.color_theme, "", "{name}");
            assert_eq!(appearance.theme, ThemeId::QMT_DARK, "{name}");
            assert_eq!(appearance.accent, Accent::Preset(Preset::ORANGE), "{name}");
            assert_eq!(appearance.palette(), Palette::dark(), "{name}");
        }
        // Neither key: the built-in theme with its own accent, still orange.
        let bare = scene("theme = \"light\"").appearance();
        assert_eq!(bare.theme, ThemeId::QMT_LIGHT);
        assert_eq!(bare.palette(), Palette::light());
    }

    #[test]
    fn scene_color_theme_is_applied() {
        use crate::theme::ThemeId;
        let appearance = scene("theme = \"dark\"\ncolor_theme = \"tokyo-night\"").appearance();
        assert_eq!(appearance.theme, ThemeId::resolve("tokyo-night", true));
        assert_eq!(appearance.theme.label(), "Tokyo Night");
        assert_eq!(
            appearance.palette().bg,
            appearance.theme.palette_swatches()[0]
        );
        // A theme of the other appearance is not used.
        let wrong = scene("theme = \"light\"\ncolor_theme = \"tokyo-night\"").appearance();
        assert_eq!(wrong.theme, ThemeId::QMT_LIGHT);
    }

    #[test]
    fn scene_color_theme_without_accent_uses_the_theme_accent() {
        use crate::theme::{Accent, ThemeId};
        let appearance = scene("color_theme = \"tokyo-night\"").appearance();
        assert_eq!(appearance.accent, Accent::Theme);
        let tokyo = ThemeId::resolve("tokyo-night", true);
        assert_eq!(appearance.palette().accent, tokyo.accent());
        assert_ne!(
            appearance.palette().accent,
            crate::theme::Palette::dark().accent
        );
    }
}
