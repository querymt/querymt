use super::*;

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

/// A string preference that reads a value of any other type as unset, so one
/// bad key never loses the whole saved state.
pub(super) fn lenient_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) => s,
        _ => String::new(),
    })
}

/// An optional string preference: anything but a non-blank string reads as
/// unset (the theme's or the app's value).
pub(super) fn lenient_opt_string<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<String>, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s),
        _ => None,
    })
}

/// An optional size preference: anything but a finite number reads as unset.
pub(super) fn lenient_opt_size<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<f32>, D::Error> {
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

/// How many models a recent list keeps.
pub(super) const RECENT_MODELS: usize = 5;

/// The setters: plain state changes (design D7). Where it matters they answer
/// whether anything changed; the store saves and notifies on top.
impl Prefs {
    /// Record an explicit pick of `key` (a selection key): first in the agent's
    /// recent picks and, when a mode is given, that mode's model.
    pub(super) fn record_pick(&mut self, agent_id: &str, mode: Option<&str>, key: &str) {
        let recent = self.recent_models.entry(agent_id.to_string()).or_default();
        recent.retain(|k| k != key);
        recent.insert(0, key.to_string());
        recent.truncate(RECENT_MODELS);
        if let Some(mode) = mode {
            self.mode_picks
                .entry(agent_id.to_string())
                .or_default()
                .insert(mode.to_string(), key.to_string());
        }
    }

    pub(super) fn set_primary_agent(&mut self, id: &str) {
        self.primary_agent = Some(id.to_string());
    }

    pub(super) fn set_launch_mode(&mut self, mode: &str) {
        self.launch_mode = mode.to_string();
    }

    pub(super) fn set_launch_reasoning(&mut self, reasoning: &str) {
        self.launch_reasoning = reasoning.to_string();
    }

    /// Include or exclude one mesh peer's sessions.
    pub(super) fn set_remote_session_peer(&mut self, node: &str, on: bool) {
        self.remote_session_peers.retain(|p| p != node);
        if on {
            self.remote_session_peers.push(node.to_string());
        }
    }

    pub(super) fn set_quick_enabled(&mut self, on: bool) -> bool {
        let changed = self.quick.enabled != on;
        self.quick.enabled = on;
        changed
    }

    pub(super) fn set_quick_shortcut(&mut self, shortcut: &str) -> bool {
        let changed = self.quick.shortcut != shortcut;
        if changed {
            self.quick.shortcut = shortcut.to_owned();
        }
        changed
    }

    pub(super) fn remember_quick_position(&mut self, display: String, position: QuickPosition) {
        self.quick.positions.insert(display, position);
    }

    pub(super) fn set_quick_picker_layout(&mut self, layout: PickerLayout) -> bool {
        let changed = self.quick.picker_layout != layout;
        self.quick.picker_layout = layout;
        changed
    }

    pub(super) fn set_schedule_timezone(&mut self, zone: String) -> bool {
        let changed = self.schedule_timezone != zone;
        if changed {
            self.schedule_timezone = zone;
        }
        changed
    }

    /// Save a workspace folder first in the list; false when it was there.
    pub(super) fn add_workspace(&mut self, path: String) -> bool {
        if self.workspaces.contains(&path) {
            return false;
        }
        self.workspaces.insert(0, path);
        true
    }

    /// Forget a saved workspace; whether it was there.
    pub(super) fn remove_workspace(&mut self, path: &str) -> bool {
        let before = self.workspaces.len();
        self.workspaces.retain(|w| w != path);
        self.workspaces.len() != before
    }

    pub(super) fn set_cwd(&mut self, cwd: String) -> bool {
        let changed = self.cwd != cwd;
        if changed {
            self.cwd = cwd;
        }
        changed
    }
}

impl AgentsStore {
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
            .flat_map(|r| r.catalog.sessions.iter())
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
        self.prefs.set_remote_session_peer(node, on);
        self.save();
        if self.prefs.show_remote_sessions {
            self.refresh_all(cx);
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

    /// Turn the quick panel on or off.
    #[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
    pub fn set_quick_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.prefs.set_quick_enabled(on) {
            self.save();
            cx.notify();
        }
    }

    /// The shortcut of the quick panel (`global-hotkey` form).
    #[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
    pub fn set_quick_shortcut(&mut self, shortcut: &str, cx: &mut Context<Self>) {
        if self.prefs.set_quick_shortcut(shortcut) {
            self.save();
            cx.notify();
        }
    }

    /// Remember where the quick panel was left on `display`, in memory: the
    /// panel writes it to disk once the window stops moving.
    #[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
    pub fn remember_quick_position(&mut self, display: String, position: QuickPosition) {
        self.prefs.remember_quick_position(display, position);
    }

    /// The layout of the quick panel's session picker.
    #[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
    pub fn set_quick_picker_layout(&mut self, layout: PickerLayout, cx: &mut Context<Self>) {
        if self.prefs.set_quick_picker_layout(layout) {
            self.save();
            cx.notify();
        }
    }

    pub fn set_primary_agent(&mut self, id: &str, cx: &mut Context<Self>) {
        self.prefs.set_primary_agent(id);
        self.save();
        cx.notify();
    }

    pub fn set_launch_mode(&mut self, mode: &str, cx: &mut Context<Self>) {
        self.prefs.set_launch_mode(mode);
        self.save();
        cx.notify();
    }

    pub fn set_launch_reasoning(&mut self, reasoning: &str, cx: &mut Context<Self>) {
        self.prefs.set_launch_reasoning(reasoning);
        self.save();
        cx.notify();
    }

    pub fn set_schedule_timezone(&mut self, zone: String) {
        if self.prefs.set_schedule_timezone(zone) {
            self.save();
        }
    }

    /// Save a workspace folder (already validated), first in the list.
    /// Returns false when it was saved before.
    pub fn add_workspace(&mut self, path: String, cx: &mut Context<Self>) -> bool {
        if !self.prefs.add_workspace(path) {
            return false;
        }
        self.save();
        cx.notify();
        true
    }

    /// Forget a saved workspace; the folder itself is untouched.
    pub fn remove_workspace(&mut self, path: &str, cx: &mut Context<Self>) {
        if self.prefs.remove_workspace(path) {
            self.save();
            cx.notify();
        }
    }

    pub fn set_cwd(&mut self, cwd: String) {
        if self.prefs.set_cwd(cwd) {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pick_is_recorded_per_mode_and_recent() {
        let mut prefs = Prefs::default();
        prefs.record_pick("a", Some("plan"), "m1");
        prefs.record_pick("a", Some("build"), "m2");
        // A pick without a mode only joins the recent list.
        prefs.record_pick("a", None, "m3");
        prefs.record_pick("b", Some("plan"), "other");

        assert_eq!(prefs.mode_picks["a"]["plan"], "m1");
        assert_eq!(prefs.mode_picks["a"]["build"], "m2");
        assert_eq!(prefs.recent_models["a"], ["m3", "m2", "m1"]);
        assert_eq!(prefs.recent_models["b"], ["other"]);

        // A repeated pick moves to the front once; the list keeps five.
        prefs.record_pick("a", Some("plan"), "m1");
        assert_eq!(prefs.recent_models["a"], ["m1", "m3", "m2"]);
        for n in 0..RECENT_MODELS + 2 {
            prefs.record_pick("a", None, &format!("x{n}"));
        }
        assert_eq!(prefs.recent_models["a"].len(), RECENT_MODELS);
        assert_eq!(
            prefs.recent_models["a"][0],
            format!("x{}", RECENT_MODELS + 1)
        );
        // The mode's own pick is not forgotten when it leaves the recent list.
        assert_eq!(prefs.mode_picks["a"]["plan"], "m1");
    }

    #[test]
    fn workspaces_are_unique_and_ordered() {
        let mut prefs = Prefs::default();
        assert!(prefs.add_workspace("/a".into()));
        assert!(prefs.add_workspace("/b".into()));
        assert!(!prefs.add_workspace("/a".into()), "saved before");
        // Newest first.
        assert_eq!(prefs.workspaces, ["/b", "/a"]);

        assert!(!prefs.remove_workspace("/missing"));
        assert!(prefs.remove_workspace("/b"));
        assert_eq!(prefs.workspaces, ["/a"]);
    }

    #[test]
    fn setters_report_whether_anything_changed() {
        let mut prefs = Prefs::default();
        let enabled = prefs.quick.enabled;
        assert!(prefs.set_quick_enabled(!enabled));
        assert!(!prefs.set_quick_enabled(!enabled));
        assert!(prefs.set_quick_shortcut("Alt+Space"));
        assert!(!prefs.set_quick_shortcut("Alt+Space"));
        assert!(prefs.set_cwd("/w".into()));
        assert!(!prefs.set_cwd("/w".into()));
        assert!(prefs.set_schedule_timezone("Europe/Berlin".into()));
        assert!(!prefs.set_schedule_timezone("Europe/Berlin".into()));

        prefs.set_remote_session_peer("n1", true);
        prefs.set_remote_session_peer("n1", true);
        assert_eq!(prefs.remote_session_peers, ["n1"]);
        prefs.set_remote_session_peer("n1", false);
        assert!(prefs.remote_session_peers.is_empty());
    }
}
