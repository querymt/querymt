//! Keyboard shortcuts (same set as the desktop app) and the palette.
//!
//! Bindings have no key context: they reach [`QmtApp`]'s root element, which
//! tracks the app focus handle so they work even when no control is focused.
//! Text inputs keep their own bindings (their context is deeper), so Ctrl/Cmd+Z
//! edits text while typing and undoes the workspace elsewhere.
//!
//! Shortcuts (Cmd on macOS, Ctrl elsewhere): N new session, P session
//! switcher (the palette's session scope), Shift+P command palette (its
//! command scope), B sidebar, Z / Shift+Z undo / redo, M model picker, T
//! reasoning, 1 to 0 sidebar sessions, F find in the open session. O belongs
//! to the quick panel, which also answers P with its session list.
//!
//! One palette, three scopes picked by the search's first character: none,
//! sessions; `>`, commands (Actions, Slash commands, Go to); `/` or `>/`, the
//! open session's slash commands (see [`scope_of`]).

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::command::{Command, CommandGroup, CommandItem};
use gpui_kit::component::input::IndentInline;
use gpui_kit::component::{Icon, IndexPath, h_flex, v_flex};
use gpui_kit::*;
use serde::Deserialize;

use super::kit;
use super::session_pane::Blocked;
use super::{Page, QmtApp, ToggleSidebar};
use crate::session::commands::CommandTraits;
use crate::session::open::SessionKey;
use crate::store::{LAUNCH_REASONING, SessionSummary};
use crate::theme::{self, Appearance, ThemeId, palette};
use crate::util::workspace_name;
use querymt_agent_session_core::view::{CommandInput, SlashCommandSource};

gpui_kit::actions!(
    querymt,
    [
        NewSession,
        ToggleCommandPalette,
        ToggleSessionSwitcher,
        UndoWorkspace,
        RedoWorkspace,
        OpenModelPicker,
        CycleReasoning,
        ChooseFolder,
        FindInSession,
        NavigateBack,
        NavigateForward,
        BackspaceBack,
        BackspaceForward,
        RefreshPage,
    ]
);

/// Open the n-th session of the sidebar (0-based; Ctrl/Cmd+0 is the tenth).
#[derive(Clone, PartialEq, Eq, Deserialize, Action)]
#[action(namespace = querymt, no_json)]
pub struct OpenSidebarSession {
    pub index: usize,
}

const DIGITS_CTRL: [&str; 10] = [
    "ctrl-1", "ctrl-2", "ctrl-3", "ctrl-4", "ctrl-5", "ctrl-6", "ctrl-7", "ctrl-8", "ctrl-9",
    "ctrl-0",
];
const DIGITS_CMD: [&str; 10] = [
    "cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-8", "cmd-9", "cmd-0",
];

/// Register the app's key bindings. Ctrl on Linux and Windows, Cmd on macOS.
pub fn bind_keys(cx: &mut App) {
    let mac = cx.platform_info().is_mac();
    let k = |cmd: &'static str, ctrl: &'static str| if mac { cmd } else { ctrl };
    let mut bindings = vec![
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
        KeyBinding::new("cmd-b", ToggleSidebar, None),
        KeyBinding::new(k("cmd-n", "ctrl-n"), NewSession, None),
        KeyBinding::new(k("cmd-p", "ctrl-p"), ToggleSessionSwitcher, None),
        KeyBinding::new(k("cmd-shift-p", "ctrl-shift-p"), ToggleCommandPalette, None),
        KeyBinding::new(k("cmd-z", "ctrl-z"), UndoWorkspace, None),
        KeyBinding::new(k("cmd-shift-z", "ctrl-shift-z"), RedoWorkspace, None),
        KeyBinding::new(k("cmd-m", "ctrl-m"), OpenModelPicker, None),
        KeyBinding::new(k("cmd-t", "ctrl-t"), CycleReasoning, None),
        // Handled by the quick panel only.
        KeyBinding::new(k("cmd-o", "ctrl-o"), ChooseFolder, None),
        // Find in the open session (main window only). A composer input is
        // not searchable, so its own `cmd-f` binding propagates to this one.
        KeyBinding::new(k("cmd-f", "ctrl-f"), FindInSession, None),
        // As browsers once did: outside a text field (whose own Backspace
        // binding is deeper, so it wins there). Browsers no longer do, so
        // the web build binds it too.
        KeyBinding::new("backspace", BackspaceBack, None),
        KeyBinding::new("shift-backspace", BackspaceForward, None),
    ];
    // The browser has its own back/forward and reload keys: unbound, they
    // reach it (the web canvas only keeps keys the app handles).
    if !cfg!(target_family = "wasm") {
        bindings.extend([
            KeyBinding::new(k("cmd-[", "alt-left"), NavigateBack, None),
            KeyBinding::new(k("cmd-]", "alt-right"), NavigateForward, None),
            KeyBinding::new("f5", RefreshPage, None),
            KeyBinding::new(k("cmd-r", "ctrl-r"), RefreshPage, None),
        ]);
    }
    let digits = if mac { DIGITS_CMD } else { DIGITS_CTRL };
    bindings.extend(
        digits
            .into_iter()
            .enumerate()
            .map(|(index, keys)| KeyBinding::new(keys, OpenSidebarSession { index }, None)),
    );
    cx.bind_keys(bindings);
}

/// What a command palette entry does.
#[derive(Clone)]
pub(super) enum PaletteTarget {
    NewSession,
    SchedulePrompt,
    ScheduleCurrentSession,
    ToggleSidebar,
    RunSetup,
    Page(Page),
    Session(Box<SessionSummary>),
    /// A slash command of the open session (`name` has no leading `/`).
    /// `blocked` is why the session cannot take it now; such a row stays in
    /// its place and picking it does nothing.
    SlashCommand {
        name: String,
        input: CommandInput,
        blocked: Option<Blocked>,
    },
    /// A subcommand of a slash command of the open session, such as
    /// `worktree list` (design D4). Picking it only puts
    /// `/<command> <subcommand> ` in the composer; nothing is sent.
    /// `blocked` is the parent's: such a row does nothing.
    SlashSubcommand {
        command: String,
        subcommand: String,
        blocked: Option<Blocked>,
    },
    /// "Select theme…": the palette lists the themes instead (design D12).
    SelectTheme,
    /// A row of the theme list.
    Theme(ThemeId),
    /// "Show tools": the tools sheet of the open session.
    ShowTools(SessionKey),
    /// "Text and fonts…": Settings > Appearance, where the Text card is.
    TextSettings,
    /// "Join mesh…": the Join dialog over the current page (design D10).
    JoinMesh,
    /// "Invite machine…": the Invite dialog, only with mesh on.
    InviteMachine,
}

/// What the palette's search lists, set by its first character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    /// No prefix: the sessions of every connected agent.
    Sessions,
    /// `>`: Actions, Slash commands and Go to.
    Commands,
    /// `/` or `>/`: the open session's slash commands only.
    Slash,
}

/// The scope a search shows and the text to match in it (the prefix is not
/// part of it). Leading spaces and the spaces between `>` and `/` are
/// ignored; nothing is stored, so deleting the prefix returns to sessions.
pub(super) fn scope_of(query: &str) -> (Scope, &str) {
    let q = query.trim_start();
    if let Some(rest) = q.strip_prefix('>') {
        let rest = rest.trim_start();
        match rest.strip_prefix('/') {
            Some(slash) => (Scope::Slash, slash),
            None => (Scope::Commands, rest),
        }
    } else if let Some(slash) = q.strip_prefix('/') {
        (Scope::Slash, slash)
    } else {
        (Scope::Sessions, q)
    }
}

/// The search field's placeholder: what the shown list searches.
fn placeholder(themes: bool, scope: Scope) -> &'static str {
    match (themes, scope) {
        (true, _) => "Search themes…",
        (false, Scope::Sessions) => "Search sessions…",
        (false, Scope::Commands) => "Search actions, commands and pages…",
        (false, Scope::Slash) => "Search slash commands…",
    }
}

/// The most rows the session scope shows.
const SESSION_ROWS: usize = 50;

/// What the palette lists (design D12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaletteMode {
    /// The scoped list: sessions, commands or slash commands, as the search
    /// says ([`scope_of`]).
    Search,
    /// The theme list. `restore` is what the window showed when it opened:
    /// closing without confirming puts it back.
    Themes { restore: Appearance },
}

/// One palette row: what it shows, what the search matches besides the
/// label, and what picking it does. Built together, so an entry's target can
/// never drift from its row (design D5).
struct PaletteEntry {
    label: SharedString,
    icon: IconName,
    /// A dimmed second line under the label (a slash command's help, or the
    /// reason it is unavailable).
    description: Option<SharedString>,
    /// A small word at the end of the first line (`Prompt`).
    mark: Option<SharedString>,
    /// The session id of a row whose session is running: the sidebar's
    /// spinner is drawn at the end of the first line.
    busy: Option<SharedString>,
    /// Drawn dimmed: the row does nothing now. Not a kit-disabled item, which
    /// would move the highlight to another row (design D4).
    dim: bool,
    keywords: Vec<String>,
    /// Marked with a check (the theme in use).
    checked: bool,
    target: PaletteTarget,
}

impl PaletteEntry {
    fn new(label: impl Into<SharedString>, icon: IconName, target: PaletteTarget) -> Self {
        Self {
            label: label.into(),
            icon,
            description: None,
            mark: None,
            busy: None,
            dim: false,
            keywords: Vec::new(),
            checked: false,
            target,
        }
    }

    fn mark(mut self, mark: impl Into<SharedString>) -> Self {
        self.mark = Some(mark.into());
        self
    }

    /// Show the running spinner, keyed by the session `id`.
    fn busy(mut self, id: impl Into<SharedString>) -> Self {
        self.busy = Some(id.into());
        self
    }

    fn dim(mut self, dim: bool) -> Self {
        self.dim = dim;
        self
    }

    fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    /// Show `description` under the label; a blank one shows nothing.
    fn description(mut self, description: impl Into<SharedString>) -> Self {
        let description = description.into();
        self.description = (!description.trim().is_empty()).then_some(description);
        self
    }

    fn keywords<S: Into<String>>(mut self, keywords: impl IntoIterator<Item = S>) -> Self {
        self.keywords.extend(keywords.into_iter().map(Into::into));
        self
    }
}

struct PaletteGroup {
    label: &'static str,
    entries: Vec<PaletteEntry>,
}

/// The groups' entries that match `query`, best first within each group
/// (the app's one matcher, `search::rank_tiered`: every word of the query
/// must match the label or, counting for half, a keyword). Empty groups are
/// dropped, and the groups are ordered by their best entry, so the first row
/// is the best match of the whole palette (Enter runs it); groups that tie
/// keep their order. An empty query keeps everything as it is.
fn filter_palette(groups: Vec<PaletteGroup>, query: &str) -> Vec<PaletteGroup> {
    if query.trim().is_empty() {
        return groups;
    }
    let mut found: Vec<(u32, PaletteGroup)> = groups
        .into_iter()
        .filter_map(|group| {
            let ranked = crate::search::rank_tiered(
                query,
                &group.entries,
                |entry| vec![entry.label.to_string()],
                |entry| entry.keywords.clone(),
            );
            // Best first: the head of the ranking is the group's score.
            let best = ranked.first()?.1;
            let mut slots: Vec<Option<PaletteEntry>> =
                group.entries.into_iter().map(Some).collect();
            let entries: Vec<PaletteEntry> = ranked
                .into_iter()
                .filter_map(|(ix, _)| slots[ix].take())
                .collect();
            Some((
                best,
                PaletteGroup {
                    label: group.label,
                    entries,
                },
            ))
        })
        .collect();
    // Stable: equal scores keep the groups' built order.
    found.sort_by_key(|(best, _)| std::cmp::Reverse(*best));
    found.into_iter().map(|(_, group)| group).collect()
}

/// The word the palette search matches a command's source by.
fn source_word(source: SlashCommandSource) -> &'static str {
    match source {
        SlashCommandSource::Builtin => "builtin",
        SlashCommandSource::Global => "global",
        SlashCommandSource::Project => "project",
        SlashCommandSource::Configured => "configured",
    }
}

/// The theme list: the dark themes, then the light ones, each in catalogue
/// order, `shown` (the theme in use) marked.
fn theme_groups(shown: ThemeId) -> Vec<PaletteGroup> {
    [
        (true, "Dark themes", IconName::Moon),
        (false, "Light themes", IconName::Sun),
    ]
    .into_iter()
    .map(|(dark, label, icon)| PaletteGroup {
        label,
        entries: ThemeId::of_appearance(dark)
            .into_iter()
            .map(|id| {
                PaletteEntry::new(id.label(), icon, PaletteTarget::Theme(id)).checked(id == shown)
            })
            .collect(),
    })
    .collect()
}

const PAGES: [(Page, IconName, &str); 8] = [
    (Page::Start, IconName::LayoutDashboard, "Start"),
    (Page::Inbox, IconName::Inbox, "Inbox"),
    (Page::Sessions, IconName::MessagesSquare, "Sessions"),
    (Page::Workspaces, IconName::FolderOpen, "Workspaces"),
    (Page::Agents, IconName::Bot, "Agents"),
    (Page::Mesh, IconName::Network, "Mesh"),
    (Page::Automations, IconName::CalendarClock, "Automations"),
    (Page::Settings, IconName::Settings, "Settings"),
];

impl QmtApp {
    /// Attach the shortcut handlers to the root element.
    pub(super) fn on_shortcuts(&self, root: Div, cx: &mut Context<Self>) -> Div {
        // Setup is left only by finishing or skipping it: app shortcuts wait.
        root.on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
            if this.page != Page::Setup {
                this.toggle_sidebar(cx)
            }
        }))
        .on_action(cx.listener(|this, _: &NewSession, window, cx| {
            if this.page != Page::Setup {
                this.new_session(window, cx)
            }
        }))
        .on_action(cx.listener(|this, _: &ToggleCommandPalette, window, cx| {
            if this.page != Page::Setup {
                this.toggle_palette(Scope::Commands, window, cx)
            }
        }))
        .on_action(cx.listener(|this, _: &ToggleSessionSwitcher, window, cx| {
            if this.page != Page::Setup {
                this.toggle_palette(Scope::Sessions, window, cx)
            }
        }))
        .on_action(cx.listener(|this, a: &OpenSidebarSession, window, cx| {
            if this.page != Page::Setup {
                this.open_sidebar_session(a.index, window, cx)
            }
        }))
        .on_action(cx.listener(|this, _: &UndoWorkspace, window, cx| {
            this.workspace_history(true, window, cx)
        }))
        .on_action(cx.listener(|this, _: &RedoWorkspace, window, cx| {
            this.workspace_history(false, window, cx)
        }))
        .on_action(cx.listener(|this, _: &OpenModelPicker, window, cx| {
            if matches!(this.page, Page::Start | Page::Session) && this.picker_agent(cx).is_some() {
                this.open_model_picker(window, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &CycleReasoning, _, cx| this.cycle_reasoning(cx)))
        .on_action(cx.listener(|this, _: &FindInSession, window, cx| {
            if this.page == Page::Session && !this.palette_open {
                this.pane.update(cx, |pane, cx| pane.open_find(window, cx));
            }
        }))
        .on_action(
            cx.listener(|this, _: &NavigateBack, window, cx| this.navigate(false, window, cx)),
        )
        .on_action(
            cx.listener(|this, _: &NavigateForward, window, cx| this.navigate(true, window, cx)),
        )
        .on_action(cx.listener(|this, _: &BackspaceBack, window, cx| {
            this.backspace_navigate(false, window, cx)
        }))
        .on_action(cx.listener(|this, _: &BackspaceForward, window, cx| {
            this.backspace_navigate(true, window, cx)
        }))
        .on_action(cx.listener(|this, _: &RefreshPage, _, cx| this.refresh_page(cx)))
        // The mouse's back and forward buttons. In the browser too: the web
        // canvas cancels pointer events, which keeps the browser from
        // handling these buttons itself.
        .on_mouse_down(
            MouseButton::Navigate(NavigationDirection::Back),
            cx.listener(|this, _, window, cx| this.navigate(false, window, cx)),
        )
        .on_mouse_down(
            MouseButton::Navigate(NavigationDirection::Forward),
            cx.listener(|this, _, window, cx| this.navigate(true, window, cx)),
        )
    }

    /// Backspace / Shift+Backspace walk the history only where nothing
    /// takes text and no dialog, popover or menu is open.
    fn backspace_navigate(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let typing = window
            .context_stack()
            .iter()
            .any(|c| c.contains("Input") || c.contains("PopupMenu"));
        if typing || self.overlay_open(cx) {
            cx.propagate();
            return;
        }
        self.navigate(forward, window, cx);
    }

    /// Ctrl/Cmd+T: next reasoning effort, for the open session or new sessions.
    fn cycle_reasoning(&mut self, cx: &mut Context<Self>) {
        match self.page {
            Page::Start => {
                let current = self.store.read(cx).prefs().reasoning().to_string();
                let n = LAUNCH_REASONING.len();
                let at = LAUNCH_REASONING
                    .iter()
                    .position(|(id, ..)| *id == current)
                    .unwrap_or(0);
                let next = LAUNCH_REASONING[(at + 1) % n].0;
                self.store
                    .update(cx, |s, cx| s.set_launch_reasoning(next, cx));
            }
            Page::Session => {
                let Some(option) = self.main_view(cx).and_then(|v| {
                    v.reasoning_option()
                        .filter(|o| !o.choices.is_empty() && !v.pending_options.contains(&o.id))
                }) else {
                    return;
                };
                let at = option
                    .choices
                    .iter()
                    .position(|(v, _)| *v == option.current)
                    .unwrap_or(0);
                let value = option.choices[(at + 1) % option.choices.len()].0.clone();
                self.pane
                    .update(cx, |pane, cx| pane.set_option(&option.id, &value, cx));
            }
            _ => {}
        }
    }

    /// Start page with the prompt focused.
    pub(super) fn new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_palette(cx);
        self.go(Page::Start, cx);
        self.prompt.update(cx, |s, cx| s.focus(window, cx));
    }

    /// Sessions as the sidebar shows them, top to bottom (Alt+1…9, palette).
    fn sidebar_sessions(&self, cx: &App) -> Vec<SessionSummary> {
        let shown = self.sidebar_shown(cx);
        shown.pinned.into_iter().chain(shown.open).collect()
    }

    fn open_sidebar_session(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.sidebar_sessions(cx).into_iter().nth(index) else {
            return;
        };
        self.close_palette(cx);
        self.open_summary(&s, cx);
        self.restore_focus(window, cx);
    }

    /// Ctrl/Cmd+Z and Ctrl/Cmd+Shift+Z in the session view. Inside a text
    /// field the shortcut belongs to the field.
    fn workspace_history(&mut self, undo: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != Page::Session || window.context_stack().iter().any(|c| c.contains("Input"))
        {
            cx.propagate();
            return;
        }
        if undo {
            let target = self.main_view(cx).and_then(|v| v.undo_target());
            if let Some(message_id) = target {
                self.pane
                    .update(cx, |pane, cx| pane.request_undo(message_id, cx));
            }
        } else {
            self.pane.update(cx, |pane, cx| pane.redo(cx));
        }
    }

    /// The shortcut of `scope` (`Sessions` or `Commands`; design D2).
    /// Closed: open with the scope's prefix. Open in the theme list or
    /// showing `scope`: close. Open in another scope: switch to it.
    pub(super) fn toggle_palette(
        &mut self,
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prefix = match scope {
            Scope::Commands => ">",
            Scope::Sessions | Scope::Slash => "",
        };
        if self.palette_open {
            let query = self.palette.read(cx).query(cx).to_string();
            let same = self.palette_mode == PaletteMode::Search && scope_of(&query).0 == scope;
            if same || self.palette_mode != PaletteMode::Search {
                self.close_palette(cx);
                self.restore_focus(window, cx);
            } else {
                self.set_palette_query(prefix, window, cx);
            }
        } else {
            self.palette_open = true;
            self.model_picker.update(cx, |picker, cx| {
                picker.close(cx);
            });
            self.options_open = false;
            self.set_palette_query(prefix, window, cx);
            self.palette.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// Replace the search with `query`, the cursor after it. The session
    /// scope's highlight rule applies when the new text is in that scope.
    fn set_palette_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.palette
            .update(cx, |s, cx| s.set_query(query.to_owned(), window, cx));
        self.sync_session_highlight(cx);
    }

    /// Highlight the previous session when the session scope has an empty
    /// search (design D6); set again by the next frame's `render_palette`.
    pub(super) fn sync_session_highlight(&mut self, cx: &App) {
        if self.palette_mode != PaletteMode::Search {
            return;
        }
        let query = self.palette.read(cx).query(cx);
        let (scope, text) = scope_of(&query);
        if scope != Scope::Sessions || !text.trim().is_empty() {
            // A highlight not yet drawn was for the empty session scope.
            self.palette_highlight = None;
            return;
        }
        let rows = self.session_rows(cx);
        let shown = self.main_key(cx).filter(|_| self.page == Page::Session);
        let first_is_shown = rows
            .first()
            .is_some_and(|s| shown == Some(SessionKey::new(&s.agent_id, &s.id)));
        let row = usize::from(first_is_shown && rows.len() > 1);
        self.palette_highlight = Some((0, row));
    }

    /// Close the palette. A theme list that was not confirmed puts the
    /// theme it opened over back (design D12); every way of closing comes
    /// through here, so none can forget it. Returns whether it was open.
    pub(super) fn close_palette(&mut self, cx: &mut Context<Self>) -> bool {
        self.palette_highlight = None;
        let was_open = std::mem::take(&mut self.palette_open);
        if let PaletteMode::Themes { restore } =
            std::mem::replace(&mut self.palette_mode, PaletteMode::Search)
        {
            let fonts = self.store.read(cx).prefs().fonts();
            theme::apply_with(restore, &fonts, cx);
            cx.notify();
        }
        was_open
    }

    /// What the window showed, theme and accent, as the preferences say.
    fn shown_appearance(&self, cx: &App) -> Appearance {
        Appearance {
            theme: palette(cx).theme,
            accent: self.store.read(cx).prefs().accent_choice(),
        }
    }

    /// "Select theme…": the palette lists the themes, the one shown marked
    /// and highlighted once the list is drawn.
    fn open_theme_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let restore = self.shown_appearance(cx);
        self.palette_mode = PaletteMode::Themes { restore };
        // The rows are the dark group, then the light one, as `theme_groups`
        // builds them.
        let dark = restore.theme.dark();
        let row = ThemeId::of_appearance(dark)
            .iter()
            .position(|id| *id == restore.theme);
        self.palette_highlight = row.map(|row| (usize::from(!dark), row));
        self.palette.update(cx, |s, cx| {
            s.set_query("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// Show `id` without saving it, with the accent the window had.
    fn preview_theme(&mut self, id: ThemeId, cx: &mut Context<Self>) {
        let PaletteMode::Themes { restore } = self.palette_mode else {
            return;
        };
        if palette(cx).theme != id {
            let fonts = self.store.read(cx).prefs().fonts();
            theme::apply_with(
                Appearance {
                    theme: id,
                    accent: restore.accent,
                },
                &fonts,
                cx,
            );
            cx.notify();
        }
    }

    /// Show the highlighted row's theme: the highlight moves by itself when
    /// the search changes the rows.
    fn sync_theme_preview(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.palette_mode, PaletteMode::Themes { .. }) {
            return;
        }
        if let Some(PaletteTarget::Theme(id)) = self.highlighted_target(cx) {
            self.preview_theme(id, cx);
        }
    }

    /// Enter on a theme: save it as the theme of its appearance. The mode
    /// follows only when that is not the appearance shown, so System stays
    /// System for a theme of the desktop's appearance.
    fn confirm_theme(&mut self, id: ThemeId, window: &mut Window, cx: &mut Context<Self>) {
        let PaletteMode::Themes { restore } = self.palette_mode else {
            return;
        };
        // Confirmed: nothing to put back.
        self.palette_mode = PaletteMode::Search;
        self.close_palette(cx);
        let dark = id.dark();
        let key = id.key().to_string();
        self.store.update(cx, |s, cx| {
            s.update_prefs(
                |p| {
                    if dark {
                        p.theme_dark = key;
                    } else {
                        p.theme_light = key;
                    }
                    if dark != restore.theme.dark() {
                        p.dark = Some(dark);
                    }
                },
                cx,
            )
        });
        self.apply_theme(window, cx);
        self.restore_focus(window, cx);
    }

    fn run_palette(&mut self, target: PaletteTarget, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            PaletteTarget::SelectTheme => return self.open_theme_list(window, cx),
            PaletteTarget::Theme(id) => return self.confirm_theme(id, window, cx),
            // Unavailable: nothing is sent and the palette stays open.
            PaletteTarget::SlashCommand {
                blocked: Some(_), ..
            }
            | PaletteTarget::SlashSubcommand {
                blocked: Some(_), ..
            } => return,
            _ => {}
        }
        self.close_palette(cx);
        match target {
            // Handled above.
            PaletteTarget::SelectTheme | PaletteTarget::Theme(_) => return,
            PaletteTarget::NewSession => return self.new_session(window, cx),
            PaletteTarget::SchedulePrompt | PaletteTarget::ScheduleCurrentSession => {
                self.open_automation_dialog(
                    matches!(target, PaletteTarget::ScheduleCurrentSession),
                    window,
                    cx,
                );
                cx.notify();
                return;
            }
            PaletteTarget::ShowTools(key) => {
                // The sheet takes the focus and gives it back when it closes.
                super::session_tools::open_tools_sheet(self.store.clone(), key, window, cx);
                return;
            }
            PaletteTarget::JoinMesh => {
                self.open_join_dialog(cx);
                return;
            }
            PaletteTarget::InviteMachine => {
                if let Some(agent) = self.store.read(cx).primary_agent() {
                    self.open_invite_dialog(&agent, cx);
                }
                return;
            }
            PaletteTarget::ToggleSidebar => self.toggle_sidebar(cx),
            PaletteTarget::RunSetup => return self.open_setup(None, cx),
            PaletteTarget::Page(page) => self.go(page, cx),
            PaletteTarget::TextSettings => {
                self.settings_tab = super::settings::SettingsTab::Appearance;
                self.go(Page::Settings, cx)
            }
            PaletteTarget::Session(s) => self.open_summary(&s, cx),
            PaletteTarget::SlashCommand { name, input, .. } => {
                return self.run_slash_command(&name, input, window, cx);
            }
            PaletteTarget::SlashSubcommand {
                command,
                subcommand,
                ..
            } => return self.prefill_slash_subcommand(&command, &subcommand, window, cx),
        }
        self.restore_focus(window, cx);
        cx.notify();
    }

    /// Picking a slash command in the palette. With no input or an optional
    /// one it is sent as a prompt (`/name`), under the same rules as a typed
    /// one: while a turn runs `send_prompt` queues it. With a required input
    /// the composer gets `/name ` (keeping a draft as the arguments), the
    /// cursor at the end and the focus, so the arguments can be typed.
    pub(super) fn run_slash_command(
        &mut self,
        name: &str,
        input: CommandInput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The main window's session pane owns the composer.
        self.pane.update(cx, |pane, cx| {
            pane.run_slash_command(name, input, window, cx)
        });
        cx.notify();
    }

    /// Picking a subcommand: the composer gets `/<command> <subcommand> `
    /// and the focus. A draft is kept as the arguments, and a subcommand
    /// already typed after the command is replaced. The cursor ends after the
    /// subcommand when a typed word was replaced and at the end otherwise.
    /// Nothing is sent, whatever the subcommand does.
    fn prefill_slash_subcommand(
        &mut self,
        command: &str,
        subcommand: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pane.update(cx, |pane, cx| {
            pane.prefill_slash_subcommand(command, subcommand, window, cx)
        });
        cx.notify();
    }

    /// The target of the highlighted palette row, if any.
    /// Read from the rows the last frame built (design D3), not rebuilt.
    fn highlighted_target(&self, cx: &App) -> Option<PaletteTarget> {
        let ix = self.palette.read(cx).selected_index()?;
        self.palette_rows.get(ix.section)?.get(ix.row).cloned()
    }

    /// Tab in the palette: put the highlighted slash command in the composer
    /// instead of running it (design D6). Only an available command that
    /// takes input does; on any other row Tab does nothing, and the key is
    /// spent either way so focus cannot leave the search field.
    fn palette_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.highlighted_target(cx) {
            Some(PaletteTarget::SlashCommand {
                name,
                input: CommandInput::Optional | CommandInput::Required,
                blocked: None,
            }) => {
                self.close_palette(cx);
                self.pane
                    .update(cx, |pane, cx| pane.prefill_slash(&name, window, cx));
                cx.notify();
            }
            // Tab on an available subcommand does what picking it does.
            Some(PaletteTarget::SlashSubcommand {
                command,
                subcommand,
                blocked: None,
            }) => {
                self.close_palette(cx);
                self.prefill_slash_subcommand(&command, &subcommand, window, cx);
            }
            _ => {}
        }
    }

    /// The command palette overlay, when open.
    pub(super) fn render_palette(
        &mut self,
        radii: Corners<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.palette_open {
            return None;
        }
        // The rows are built and filtered once per frame (design D3); the
        // targets stay for `highlighted_target` and the theme preview.
        let query = self.palette.read(cx).query(cx).to_string();
        let groups = self.scoped_groups(&query, cx);
        self.palette_rows = Rc::new(
            groups
                .iter()
                .map(|g| g.entries.iter().map(|e| e.target.clone()).collect())
                .collect(),
        );
        let themes = matches!(self.palette_mode, PaletteMode::Themes { .. });
        let highlight = self.palette_highlight.take();
        if themes || highlight.is_some() {
            // After this frame the list's rows exist: highlight the row the
            // list asks for (the theme in use, the previous session), then
            // show the highlighted theme.
            let this = cx.entity().downgrade();
            let state = self.palette.clone();
            window.defer(cx, move |window, cx| {
                if let Some((section, row)) = highlight {
                    state.update(cx, |s, cx| {
                        s.set_selected_index(
                            Some(IndexPath::default().section(section).row(row)),
                            window,
                            cx,
                        )
                    });
                }
                if themes {
                    let _ = this.update(cx, |this, cx| this.sync_theme_preview(cx));
                }
            });
        }
        let p = *palette(cx);
        let card = div()
            .id("palette-card")
            .w(px(560.))
            .p_1()
            .rounded(px(16.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .on_click(|_, _, cx| cx.stop_propagation())
            // Tab is bound to an action of the search field, which runs
            // before key-down listeners: catch the action first. The key-down
            // listener covers a keymap that does not bind Tab.
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                this.palette_tab(window, cx);
                cx.stop_propagation();
            }))
            // The kit's Escape first clears a non-empty search. With only a
            // prefix typed (`>` from Cmd+Shift+P) that would drop to the
            // session scope instead of closing, so Escape closes then.
            .capture_action(
                cx.listener(|this, _: &gpui_kit::base::actions::Cancel, window, cx| {
                    let query = this.palette.read(cx).query(cx);
                    if this.palette_mode == PaletteMode::Search
                        && !query.is_empty()
                        && scope_of(&query).1.is_empty()
                    {
                        this.close_palette(cx);
                        this.restore_focus(window, cx);
                        cx.notify();
                        cx.stop_propagation();
                    }
                }),
            )
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let m = ev.keystroke.modifiers;
                if ev.keystroke.key != "tab" || m.modified() {
                    return;
                }
                this.palette_tab(window, cx);
                cx.stop_propagation();
            }))
            .child(self.palette_view(groups, &query, cx));
        Some(
            div()
                .id("scrim-palette")
                .absolute()
                .inset_0()
                .rounded_tl(radii.top_left)
                .rounded_tr(radii.top_right)
                .rounded_bl(radii.bottom_left)
                .rounded_br(radii.bottom_right)
                .bg(black().opacity(if p.dark { 0.55 } else { 0.28 }))
                .occlude()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(96.))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.close_palette(cx);
                    this.restore_focus(window, cx);
                    cx.notify();
                }))
                .child(card)
                .into_any_element(),
        )
    }

    /// The palette (Ctrl/Cmd+P sessions, Ctrl/Cmd+Shift+P commands), drawn
    /// from `groups`, which `render_palette` built for `query`.
    fn palette_view(
        &self,
        groups: Vec<PaletteGroup>,
        query: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The kit does not filter (`filterable(false)`): the groups are
        // built for the current query, and `on_confirm`'s index path counts
        // into exactly these groups, so targets cannot drift from rows.
        let targets = self.palette_rows.clone();
        let themes = matches!(self.palette_mode, PaletteMode::Themes { .. });
        let (scope, text) = scope_of(query);
        let empty_line = (!themes)
            .then(|| self.empty_line(scope, text, !groups.is_empty(), cx))
            .flatten();
        let prefix_hint = !themes && scope == Scope::Sessions && text.trim().is_empty();
        let placeholder = placeholder(themes, scope);
        let p = *palette(cx);
        let this = cx.entity().downgrade();
        let cancel = this.clone();
        let requery = this.clone();
        let selected = this.clone();
        let on_select_targets = targets.clone();
        let mut command = Command::new(&self.palette)
            .placeholder(placeholder)
            .max_h(px(380.))
            .bordered(false)
            .filterable(false)
            // A new query rebuilds the groups on the next render.
            .on_query(move |_, _, cx| {
                let _ = requery.update(cx, |this, cx| {
                    this.sync_session_highlight(cx);
                    cx.notify()
                });
            })
            // Moving the highlight over the theme list shows that theme.
            .on_select(move |ix: IndexPath, _, cx| {
                let Some(PaletteTarget::Theme(id)) = on_select_targets
                    .get(ix.section)
                    .and_then(|g| g.get(ix.row))
                    .cloned()
                else {
                    return;
                };
                let _ = selected.update(cx, |this, cx| this.preview_theme(id, cx));
            });
        for group in groups {
            command = command.group(CommandGroup::new().label(group.label).items(
                group.entries.into_iter().map(move |e| {
                    let item = CommandItem::new()
                        .label(e.label.clone())
                        .icon(e.icon)
                        .checked(e.checked)
                        .keywords(e.keywords);
                    // The kit draws icon and label only; a description, a
                    // mark or a dimmed row needs a row of our own (the
                    // label and keywords still search).
                    if e.description.is_none() && e.mark.is_none() && e.busy.is_none() && !e.dim {
                        return item;
                    }
                    let (label, icon, description, mark, busy, dim) =
                        (e.label, e.icon, e.description, e.mark, e.busy, e.dim);
                    let (name_color, icon_color) = if dim {
                        (p.dim, p.dim)
                    } else {
                        (p.text, p.muted)
                    };
                    item.child(move |_, _| {
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(icon).size_4().text_color(icon_color))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_sm()
                                                    .text_color(name_color)
                                                    .whitespace_nowrap()
                                                    .truncate()
                                                    .child(label.clone()),
                                            )
                                            .children(mark.clone().map(|mark| {
                                                div()
                                                    .flex_none()
                                                    .text_xs()
                                                    .text_color(p.muted)
                                                    .child(mark)
                                            }))
                                            // The sidebar's running spinner.
                                            .children(busy.clone().map(|id| {
                                                div().flex_none().child(kit::spinner(
                                                    kit::keyed("palette-spin", id),
                                                    13.,
                                                    p.success,
                                                ))
                                            })),
                                    )
                                    .children(description.clone().map(|description| {
                                        div()
                                            .text_xs()
                                            .text_color(p.muted)
                                            .whitespace_nowrap()
                                            .truncate()
                                            .child(description)
                                    })),
                            )
                    })
                }),
            ));
        }
        // While an available command with optional input is highlighted:
        // Enter runs it, Tab adds arguments. The footer is built with the
        // state at render, so it follows the highlight.
        let footer_targets = targets.clone();
        // The footer carries the empty-state line, so the kit's own empty
        // message steps aside when there is one.
        if empty_line.is_some() {
            command = command.empty(|_, _, _| div());
        }
        command = command.footer(move |state, _, _| {
            let optional = state
                .selected_index()
                .and_then(|ix| footer_targets.get(ix.section)?.get(ix.row))
                .is_some_and(|t| {
                    matches!(
                        t,
                        PaletteTarget::SlashCommand {
                            input: CommandInput::Optional,
                            blocked: None,
                            ..
                        }
                    )
                });
            let key = |k: &'static str| {
                Keystroke::parse(k)
                    .ok()
                    .map(gpui_kit::component::kbd::Kbd::new)
            };
            let line = |el: Div| {
                el.flex()
                    .items_center()
                    .gap_1p5()
                    .px_3()
                    .py_1p5()
                    .text_xs()
                    .text_color(p.muted)
            };
            // In this priority: the Enter/Tab hint, the empty-state line,
            // the prefix line.
            if optional {
                line(div().debug_selector(|| "palette-key-hint".into()))
                    .children(key("enter"))
                    .child("to run")
                    .child("·")
                    .children(key("tab"))
                    .child("to add arguments")
            } else if let Some(text) = empty_line {
                line(div().debug_selector(|| "palette-empty".into())).child(text)
            } else if prefix_hint {
                line(div().debug_selector(|| "palette-scope-hint".into()))
                    .child(">")
                    .child("commands")
                    .child("·")
                    .child("/")
                    .child("slash commands")
            } else {
                div()
            }
        });
        command
            .on_confirm(move |ix: IndexPath, window, cx| {
                let Some(target) = targets.get(ix.section).and_then(|g| g.get(ix.row)).cloned()
                else {
                    return;
                };
                let _ = this.update(cx, |this, cx| this.run_palette(target, window, cx));
            })
            .on_cancel(move |window, cx| {
                let _ = cancel.update(cx, |this, cx| {
                    this.close_palette(cx);
                    this.restore_focus(window, cx);
                    cx.notify();
                });
            })
            .into_any_element()
    }

    /// Every group of the command scope for the current state, unfiltered:
    /// Actions, the open session's slash commands (only on the session page,
    /// and only when it advertises some) and Go to; or the theme list while
    /// that is shown. Sessions have a scope of their own
    /// ([`Self::session_groups`]).
    fn palette_groups(&self, cx: &App) -> Vec<PaletteGroup> {
        if let PaletteMode::Themes { restore } = self.palette_mode {
            return theme_groups(restore.theme);
        }
        let mut actions = vec![
            PaletteEntry::new("New session", IconName::Plus, PaletteTarget::NewSession),
            PaletteEntry::new(
                "Toggle sidebar",
                IconName::PanelLeftClose,
                PaletteTarget::ToggleSidebar,
            ),
        ];
        for (current, target, label) in [
            (false, PaletteTarget::SchedulePrompt, "Schedule a prompt…"),
            (
                true,
                PaletteTarget::ScheduleCurrentSession,
                "Schedule current session…",
            ),
        ] {
            if self.has_automation_target(current, cx) {
                actions.push(
                    PaletteEntry::new(label, IconName::CalendarClock, target)
                        .keywords(["automation"]),
                );
            }
        }
        if self.page == Page::Session
            && let Some(key) = super::session_tools::offered_for(self.pane.read(cx), cx)
        {
            actions.push(
                PaletteEntry::new(
                    "Show tools",
                    IconName::Wrench,
                    PaletteTarget::ShowTools(key),
                )
                .keywords(["mcp", "servers", "inventory"]),
            );
        }
        actions.push(
            PaletteEntry::new("Join mesh…", IconName::Ticket, PaletteTarget::JoinMesh)
                .keywords(["invite", "link", "machine", "qmt"]),
        );
        let mesh_on = {
            let store = self.store.read(cx);
            store
                .primary_agent()
                .and_then(|a| store.runtime(&a))
                .is_some_and(|rt| rt.feature("mesh"))
        };
        if mesh_on {
            actions.push(
                PaletteEntry::new(
                    "Invite machine…",
                    IconName::Plus,
                    PaletteTarget::InviteMachine,
                )
                .keywords(["join", "link", "qr", "mesh"]),
            );
        }
        actions.push(
            PaletteEntry::new(
                "Select theme…",
                IconName::Palette,
                PaletteTarget::SelectTheme,
            )
            .keywords(["colour", "color", "appearance", "dark", "light"]),
        );
        actions.push(
            PaletteEntry::new(
                "Text and fonts…",
                IconName::ALargeSmall,
                PaletteTarget::TextSettings,
            )
            .keywords([
                "font",
                "fonts",
                "text size",
                "font size",
                "zoom",
                "typeface",
                "interface",
                "code font",
                "monospace",
            ]),
        );
        actions.push(
            PaletteEntry::new("Run setup", IconName::Wand, PaletteTarget::RunSetup).keywords([
                "onboarding",
                "first run",
                "providers",
            ]),
        );
        let mut groups = vec![PaletteGroup {
            label: "Actions",
            entries: actions,
        }];
        groups.extend(self.slash_group(cx));
        groups.push(PaletteGroup {
            label: "Go to",
            entries: PAGES
                .iter()
                .map(|(page, icon, label)| {
                    PaletteEntry::new(*label, *icon, PaletteTarget::Page(*page))
                })
                .collect(),
        });
        groups
    }

    /// The open session's slash commands and their subcommands (only on the
    /// session page, and only when it advertises some). The command scope
    /// and the slash scope both list exactly this group.
    fn slash_group(&self, cx: &App) -> Option<PaletteGroup> {
        let pane = self.pane.read(cx);
        let commands = pane.slash_commands(cx);
        if self.page != Page::Session || commands.is_empty() {
            return None;
        }
        {
            Some(PaletteGroup {
                label: "Slash commands",
                entries: commands
                    .iter()
                    .flat_map(|c| {
                        let traits = CommandTraits::of(c);
                        let blocked = pane.readiness(Some(c), cx).err();
                        // The bare name: the palette lists commands, it is
                        // not the composer. A required input ends it with
                        // `…`. The second line is the agent's own help text,
                        // or why the session cannot take the command now.
                        let label = if traits.input == CommandInput::Required {
                            format!("{}…", c.name)
                        } else {
                            c.name.clone()
                        };
                        let second: String = blocked.map_or_else(
                            || c.description.clone(),
                            |reason| reason.reason().to_owned(),
                        );
                        let mut entry = PaletteEntry::new(
                            label,
                            IconName::SquareSlash,
                            PaletteTarget::SlashCommand {
                                name: c.name.clone(),
                                input: traits.input,
                                blocked,
                            },
                        )
                        .description(second)
                        .dim(blocked.is_some())
                        .keywords(
                            std::iter::once(c.description.clone())
                                .chain(c.input_hint.clone().filter(|h| !h.is_empty()))
                                .chain(traits.source.map(source_word).map(str::to_owned))
                                .chain(traits.is_prompt().then(|| "prompt".to_owned())),
                        );
                        if traits.is_prompt() {
                            entry = entry.mark("Prompt");
                        }
                        // Each subcommand follows its command, in the
                        // agent's order, with the parent's readiness and
                        // source (design D4).
                        let subcommands = c.subcommands.iter().map(move |sub| {
                            PaletteEntry::new(
                                format!("{} {}…", c.name, sub.name),
                                IconName::SquareSlash,
                                PaletteTarget::SlashSubcommand {
                                    command: c.name.clone(),
                                    subcommand: sub.name.clone(),
                                    blocked,
                                },
                            )
                            .description(blocked.map_or_else(
                                || sub.description.clone(),
                                |reason| reason.reason().to_owned(),
                            ))
                            .dim(blocked.is_some())
                            .keywords(
                                std::iter::once(sub.description.clone())
                                    .chain(traits.source.map(source_word).map(str::to_owned))
                                    .chain(traits.is_prompt().then(|| "prompt".to_owned())),
                            )
                        });
                        std::iter::once(entry).chain(subcommands)
                    })
                    .collect(),
            })
        }
    }

    /// The groups the palette shows for `query`, built and filtered in one
    /// pass: the theme list, or the scope the query's prefix names.
    fn scoped_groups(&self, query: &str, cx: &App) -> Vec<PaletteGroup> {
        #[cfg(test)]
        PALETTE_BUILDS.with(|n| n.set(n.get() + 1));
        if let PaletteMode::Themes { restore } = self.palette_mode {
            return filter_palette(theme_groups(restore.theme), query);
        }
        let (scope, text) = scope_of(query);
        match scope {
            Scope::Sessions => self.session_groups(text, cx),
            Scope::Commands => filter_palette(self.palette_groups(cx), text),
            Scope::Slash => filter_palette(self.slash_group(cx).into_iter().collect(), text),
        }
    }

    /// The top-level sessions of the connected agents (a mesh peer's only
    /// when the app lists its sessions), in the order of design D5: last
    /// shown, then recently opened, then open before resolved or archived,
    /// then last update, newest first.
    fn session_rows<'a>(&self, cx: &'a App) -> Vec<&'a SessionSummary> {
        let store = self.store.read(cx);
        let shown: HashMap<(&str, &str), usize> = self
            .nav
            .shown
            .iter()
            .enumerate()
            .map(|(at, k)| ((k.agent.as_str(), k.session.as_str()), at))
            .collect();
        let recent: HashMap<(&str, &str), usize> = store
            .prefs()
            .recent_sessions
            .iter()
            .enumerate()
            .map(|(at, (agent, session))| ((agent.as_str(), session.as_str()), at))
            .collect();
        let mut rows: Vec<&SessionSummary> = store
            .all_sessions()
            .into_iter()
            .filter(|s| s.root)
            .collect();
        rows.sort_by(|a, b| {
            let key = |s: &SessionSummary| {
                let at = (s.agent_id.as_str(), s.id.as_str());
                (
                    shown.get(&at).copied().unwrap_or(usize::MAX),
                    recent.get(&at).copied().unwrap_or(usize::MAX),
                    !s.open,
                )
            };
            key(a)
                .cmp(&key(b))
                .then_with(|| b.updated_at.cmp(&a.updated_at))
        });
        rows
    }

    /// The session scope: one group of at most [`SESSION_ROWS`] rows. A
    /// search ranks every session before the cut (title first, workspace and
    /// agent below); equal matches keep the order of [`Self::session_rows`].
    fn session_groups(&self, text: &str, cx: &App) -> Vec<PaletteGroup> {
        let store = self.store.read(cx);
        let rows = self.session_rows(cx);
        let named = store.connected_ids().len() > 1;
        let agent_name = |id: &str| {
            store
                .config(id)
                .map_or_else(|| id.to_owned(), |c| c.name.clone())
        };
        let order: Vec<usize> = if text.trim().is_empty() {
            (0..rows.len().min(SESSION_ROWS)).collect()
        } else {
            crate::search::rank_tiered(
                text,
                &rows,
                |s| vec![s.display_title()],
                |s| vec![workspace_name(&s.cwd).to_string(), agent_name(&s.agent_id)],
            )
            .into_iter()
            .take(SESSION_ROWS)
            .map(|(ix, _)| ix)
            .collect()
        };
        let entries: Vec<PaletteEntry> = order
            .into_iter()
            .map(|ix| {
                let s = rows[ix];
                let workspace = workspace_name(&s.cwd).to_string();
                let agent = agent_name(&s.agent_id);
                let description = if named {
                    format!("{workspace} · {agent}")
                } else {
                    workspace.clone()
                };
                // Marked, not dimmed: these rows open.
                let mark = if s.archived {
                    Some("Archived")
                } else if s.resolved {
                    Some("Resolved")
                } else {
                    None
                };
                let mut entry = PaletteEntry::new(
                    s.display_title(),
                    IconName::MessageSquare,
                    PaletteTarget::Session(Box::new(s.clone())),
                )
                .description(description)
                .keywords([workspace, agent]);
                if let Some(mark) = mark {
                    entry = entry.mark(mark);
                }
                if s.running() {
                    entry = entry.busy(s.id.clone());
                }
                entry
            })
            .collect();
        if entries.is_empty() {
            return Vec::new();
        }
        vec![PaletteGroup {
            label: "Sessions",
            entries,
        }]
    }

    /// What the footer says when the scope lists no row (design D7).
    fn empty_line(
        &self,
        scope: Scope,
        text: &str,
        has_rows: bool,
        cx: &App,
    ) -> Option<&'static str> {
        if has_rows {
            return None;
        }
        match scope {
            Scope::Sessions if !text.trim().is_empty() => {
                Some("No session matches. Type > to search commands.")
            }
            // A session still launching has no commands yet: it is not open.
            Scope::Slash if self.slash_group(cx).is_none() => Some(
                if self.page == Page::Session && self.pane.read(cx).session().is_some() {
                    "This session has no commands."
                } else {
                    "Slash commands need an open session."
                },
            ),
            _ => None,
        }
    }
}

// How many times the palette's rows were built (tests).
#[cfg(test)]
thread_local! {
    static PALETTE_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests;
