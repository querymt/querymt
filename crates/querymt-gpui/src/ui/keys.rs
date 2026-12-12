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
mod tests {
    // Not `super::*`: the gpui glob brings a `test` macro that shadows `#[test]`.
    use super::{PaletteEntry, PaletteGroup, PaletteTarget, filter_palette};
    use crate::session::SessionView;
    use crate::store::AgentsStore;
    use crate::ui::session_pane::Blocked;
    use crate::ui::{Page, QmtApp};
    use gpui_kit::assets::IconName;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};
    use querymt_agent_session_core::view::CommandInput;
    use serde_json::{Value, json};

    const COMPACT: &str = "Summarize the conversation now to free up context";

    struct Rig {
        handle: AnyWindowHandle,
        app: Entity<QmtApp>,
        requests: async_channel::Receiver<String>,
    }

    /// A session view of "test-agent" that advertises `commands`.
    fn session_with(commands: Value) -> SessionView {
        let mut view = SessionView::new("test-agent", "s1", "/w", "t");
        view.session_update(&json!({ "sessionId": "s1", "update": {
            "sessionUpdate": "available_commands_update", "availableCommands": commands } }));
        view
    }

    /// `/compact` takes optional input (its descriptor says so), `/worktree`
    /// has no input and no descriptor.
    fn two_commands() -> Value {
        json!([
            { "name": "compact", "description": COMPACT,
              "input": { "hint": "[optional instructions]" },
              "_meta": { "querymt": { "source": "builtin", "effect": "action",
                  "input": "optional", "accepts": ["prompt", "queue"] } } },
            { "name": "worktree", "description": "Work in a git worktree" },
        ])
    }

    /// `compact` (optional input, accepts queueing), `explain` (a project
    /// prompt command with required input) and `worktree` (required input,
    /// accepts only the prompt submission).
    fn described_commands() -> Value {
        json!([
            { "name": "compact", "description": COMPACT,
              "input": { "hint": "[optional instructions]" },
              "_meta": { "querymt": { "source": "builtin", "effect": "action",
                  "input": "optional", "accepts": ["prompt", "queue"] } } },
            { "name": "explain", "description": "Explain a topic",
              "input": { "hint": "[topic]" },
              "_meta": { "querymt": { "source": "project", "effect": "prompt",
                  "input": "required", "accepts": ["prompt", "queue"] } } },
            { "name": "worktree", "description": "Work in a git worktree",
              "input": { "hint": "[subcommand]" },
              "_meta": { "querymt": { "source": "builtin", "effect": "action",
                  "input": "required", "accepts": ["prompt"] } } },
        ])
    }

    /// A running turn the agent lets the app queue into.
    fn running_session(commands: Value) -> SessionView {
        let mut view = session_with(commands);
        view.phase = "model".into();
        view
    }

    fn with_turn_control(store: &mut AgentsStore) {
        store
            .runtime_mut_for_test("test-agent")
            .connection
            .capabilities = Some(json!({
            "features": { "steering": true },
            "methods": ["querymt/session/steer", "querymt/session/queue",
                        "querymt/session/runtimeState"],
        }));
    }

    fn slash_rows(groups: &[PaletteGroup]) -> Vec<&PaletteEntry> {
        groups
            .iter()
            .filter(|g| g.label == "Slash commands")
            .flat_map(|g| &g.entries)
            .collect()
    }

    fn rig(
        cx: &mut TestAppContext,
        page: Page,
        view: Option<SessionView>,
        setup: impl FnOnce(&mut AgentsStore),
    ) -> Rig {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::launch::peer_fixture();
        let (_rpc, requests) = store.rpc_for_test("test-agent");
        // Before the view: its session is bound to the agent as set up here.
        setup(&mut store);
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|cx| {
                let mut store = store;
                if let Some(view) = view {
                    store.install_main_for_test(view, cx);
                }
                store
            });
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.go(page, cx));
            window.render_frame(cx);
        })
        .unwrap();
        Rig {
            handle,
            app,
            requests,
        }
    }

    fn groups(cx: &mut TestAppContext, rig: &Rig) -> Vec<PaletteGroup> {
        rig.app.read_with(cx, |app, cx| app.palette_groups(cx))
    }

    fn group_labels(groups: &[PaletteGroup]) -> Vec<&'static str> {
        groups.iter().map(|g| g.label).collect()
    }

    fn entry_labels(groups: &[PaletteGroup], group: &str) -> Vec<String> {
        groups
            .iter()
            .find(|g| g.label == group)
            .map(|g| g.entries.iter().map(|e| e.label.to_string()).collect())
            .unwrap_or_default()
    }

    /// The target of the entry labelled `label`.
    fn target_of(groups: &[PaletteGroup], label: &str) -> PaletteTarget {
        groups
            .iter()
            .flat_map(|g| &g.entries)
            .find(|e| e.label.as_ref() == label)
            .unwrap_or_else(|| panic!("no entry {label}"))
            .target
            .clone()
    }

    fn pick(cx: &mut TestAppContext, rig: &Rig, target: PaletteTarget) {
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.palette_open = true;
                app.run_palette(target, window, cx)
            });
            window.render_frame(cx);
        })
        .unwrap();
        // A request goes out when its future is first polled.
        cx.run_until_parked();
    }

    /// The JSON requests sent to the agent so far.
    fn sent(rig: &Rig) -> Vec<Value> {
        std::iter::from_fn(|| rig.requests.try_recv().ok())
            .map(|line| serde_json::from_str(&line).expect("a JSON-RPC line"))
            .collect()
    }

    /// Text of the `session/prompt` requests in `requests`.
    fn prompts(requests: &[Value]) -> Vec<String> {
        requests
            .iter()
            .filter(|r| r["method"] == "session/prompt")
            .map(|r| {
                r["params"]["prompt"][0]["text"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    }

    #[gpui_kit::test]
    fn palette_lists_session_commands(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            |_| {},
        );
        let all = groups(cx, &rig);
        // After Actions, before Go to.
        let labels = group_labels(&all);
        let at = labels.iter().position(|l| *l == "Slash commands").unwrap();
        assert_eq!(labels[at - 1], "Actions");
        assert_eq!(labels[at + 1], "Go to");
        assert_eq!(
            entry_labels(&all, "Slash commands"),
            ["compact", "worktree"]
        );
        // The row shows the agent's help under the name.
        let descriptions: Vec<Option<&str>> = all
            .iter()
            .find(|g| g.label == "Slash commands")
            .unwrap()
            .entries
            .iter()
            .map(|e| e.description.as_deref())
            .collect();
        assert_eq!(descriptions[0], Some(COMPACT));
        assert!(descriptions[1].is_some(), "every command shows its help");
        assert!(matches!(
            target_of(&all, "compact"),
            PaletteTarget::SlashCommand {
                ref name,
                input: CommandInput::Optional,
                blocked: None
            } if name == "compact"
        ));
        assert!(matches!(
            target_of(&all, "worktree"),
            PaletteTarget::SlashCommand {
                ref name,
                input: CommandInput::None,
                blocked: None
            } if name == "worktree"
        ));
        // The search matches the description: `free context` finds /compact
        // (words in order or not), and the other command drops out.
        for query in ["free context", "context free", "instructions"] {
            let found = filter_palette(groups(cx, &rig), query);
            assert_eq!(group_labels(&found), ["Slash commands"], "{query}");
            assert_eq!(
                entry_labels(&found, "Slash commands"),
                ["compact"],
                "{query}"
            );
        }
        // The name matches too and ranks first. (Typo tolerance lets the long
        // description of /compact match `worktree` loosely, below it; the
        // composer list, which matches names only, does not have this.)
        let found = filter_palette(groups(cx, &rig), "worktree");
        assert_eq!(entry_labels(&found, "Slash commands")[0], "worktree");
        // Other groups still filter by label.
        let found = filter_palette(groups(cx, &rig), "sidebar");
        assert_eq!(entry_labels(&found, "Actions"), ["Toggle sidebar"]);
        assert!(entry_labels(&found, "Slash commands").is_empty());
    }

    fn with_tools_method(store: &mut AgentsStore) {
        store
            .runtime_mut_for_test("test-agent")
            .connection
            .capabilities = Some(json!({
            "methods": ["querymt/session/tools"],
        }));
    }

    /// Spec "Open the tools view" / "Agent without inventory": the palette
    /// offers "Show tools" for the open session when its agent lists
    /// `querymt/session/tools`, only on the session page, and picking it
    /// reads the inventory.
    #[gpui_kit::test]
    fn palette_offers_show_tools(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            with_tools_method,
        );
        let all = groups(cx, &rig);
        assert!(
            entry_labels(&all, "Actions").contains(&"Show tools".to_string()),
            "{:?}",
            entry_labels(&all, "Actions")
        );
        let target = target_of(&all, "Show tools");
        assert!(matches!(&target, PaletteTarget::ShowTools(key) if key.session.as_str() == "s1"));
        pick(cx, &rig, target);
        let read: Vec<Value> = sent(&rig)
            .into_iter()
            .filter(|r| r["method"] == "_querymt/session/tools")
            .collect();
        assert_eq!(read.len(), 1, "the inventory of the session is read");
        assert_eq!(read[0]["params"]["sessionId"], "s1");

        // Not on the start page.
        let start = self::rig(cx, Page::Start, None, with_tools_method);
        assert!(!entry_labels(&groups(cx, &start), "Actions").contains(&"Show tools".to_string()));
        // Not for an agent that does not list the method.
        let plain = self::rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            |_| {},
        );
        assert!(!entry_labels(&groups(cx, &plain), "Actions").contains(&"Show tools".to_string()));
    }

    /// Regression: with the groups in their built order, `comp` listed the
    /// action `Schedule a prompt…` (its letters are scattered over the label)
    /// above the command `compact`, and Enter ran the weaker match.
    #[gpui_kit::test]
    fn groups_are_ordered_by_their_best_match(_cx: &mut TestAppContext) {
        let actions = PaletteGroup {
            label: "Actions",
            entries: vec![
                PaletteEntry::new("New session", IconName::Plus, PaletteTarget::NewSession),
                PaletteEntry::new(
                    "Schedule a prompt…",
                    IconName::CalendarClock,
                    PaletteTarget::SchedulePrompt,
                )
                .keywords(["automation"]),
            ],
        };
        let slash = PaletteGroup {
            label: "Slash commands",
            entries: vec![
                PaletteEntry::new(
                    "compact",
                    IconName::SquareSlash,
                    PaletteTarget::SlashCommand {
                        name: "compact".into(),
                        input: CommandInput::Optional,
                        blocked: None,
                    },
                )
                .description(COMPACT)
                .keywords([COMPACT]),
            ],
        };
        let found = filter_palette(vec![actions, slash], "comp");
        // Both still match: the action stays listed, below the command.
        assert_eq!(group_labels(&found), ["Slash commands", "Actions"]);
        assert_eq!(entry_labels(&found, "Actions"), ["Schedule a prompt…"]);
        assert!(matches!(
            found[0].entries[0].target,
            PaletteTarget::SlashCommand { ref name, .. } if name == "compact"
        ));
        // A query only the action matches puts it first again, and the
        // built order is the tie-breaker.
        let actions = PaletteGroup {
            label: "Actions",
            entries: vec![PaletteEntry::new(
                "Toggle sidebar",
                IconName::PanelLeftClose,
                PaletteTarget::ToggleSidebar,
            )],
        };
        let other = PaletteGroup {
            label: "Go to",
            entries: vec![PaletteEntry::new(
                "Toggle sidebar",
                IconName::LayoutDashboard,
                PaletteTarget::Page(Page::Start),
            )],
        };
        let found = filter_palette(vec![actions, other], "toggle");
        assert_eq!(
            group_labels(&found),
            ["Actions", "Go to"],
            "ties keep order"
        );
        // An empty query keeps the built order untouched.
        let slash_last = vec![
            PaletteGroup {
                label: "Actions",
                entries: vec![PaletteEntry::new(
                    "New session",
                    IconName::Plus,
                    PaletteTarget::NewSession,
                )],
            },
            PaletteGroup {
                label: "Slash commands",
                entries: vec![PaletteEntry::new(
                    "compact",
                    IconName::SquareSlash,
                    PaletteTarget::NewSession,
                )],
            },
        ];
        assert_eq!(
            group_labels(&filter_palette(slash_last, "")),
            ["Actions", "Slash commands"]
        );
    }

    /// The first row of the filtered palette is what Enter runs.
    #[gpui_kit::test]
    fn the_best_match_is_the_first_row(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            |_| {},
        );
        let found = filter_palette(groups(cx, &rig), "comp");
        assert_eq!(group_labels(&found)[0], "Slash commands");
        assert!(matches!(
            found[0].entries[0].target,
            PaletteTarget::SlashCommand { ref name, .. } if name == "compact"
        ));
        // `work` is the other command's name; its group leads too.
        let found = filter_palette(groups(cx, &rig), "worktree");
        assert!(matches!(
            found[0].entries[0].target,
            PaletteTarget::SlashCommand { ref name, .. } if name == "worktree"
        ));
    }

    #[gpui_kit::test]
    fn no_slash_group_without_a_session(cx: &mut TestAppContext) {
        // The Start page: no session, no group.
        let rig_start = rig(cx, Page::Start, None, |_| {});
        assert!(!group_labels(&groups(cx, &rig_start)).contains(&"Slash commands"));
        // An open session that advertises nothing.
        let rig_empty = rig(cx, Page::Session, Some(session_with(json!([]))), |_| {});
        assert!(!group_labels(&groups(cx, &rig_empty)).contains(&"Slash commands"));
        // A session that is open but not on screen: the commands belong to
        // the session page.
        let rig_away = rig(cx, Page::Start, Some(session_with(two_commands())), |_| {});
        assert!(!group_labels(&groups(cx, &rig_away)).contains(&"Slash commands"));
    }

    // appearance / Text: found by what a user would call it, and it opens the
    // Text card's page.
    #[gpui_kit::test]
    fn font_and_zoom_words_find_the_text_settings(cx: &mut TestAppContext) {
        let rig = rig(cx, Page::Sessions, None, |_| {});
        for word in ["font", "text size", "zoom", "typeface", "monospace"] {
            let found = filter_palette(groups(cx, &rig), word);
            assert!(
                entry_labels(&found, "Actions").contains(&"Text and fonts…".to_string()),
                "{word}"
            );
        }
        pick(cx, &rig, PaletteTarget::TextSettings);
        rig.app.read_with(cx, |app, _| {
            assert_eq!(app.page_for_test().0, Page::Settings);
            assert!(app.settings_tab == crate::ui::settings::SettingsTab::Appearance);
        });
    }

    #[gpui_kit::test]
    fn palette_targets_stay_aligned_without_sessions(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            |_| {},
        );
        let all = groups(cx, &rig);
        // The Sessions group is absent, and the Slash group sits between two
        // others: every row must still carry its own target.
        assert!(!group_labels(&all).contains(&"Sessions"));
        for group in &all {
            for entry in &group.entries {
                match (&entry.target, group.label) {
                    (PaletteTarget::SlashCommand { name, .. }, "Slash commands") => {
                        assert_eq!(entry.label.as_ref(), name.as_str());
                    }
                    (PaletteTarget::Page(page), "Go to") => {
                        let label = super::PAGES.iter().find(|(p, ..)| p == page).unwrap().2;
                        assert_eq!(entry.label.as_ref(), label);
                    }
                    (
                        PaletteTarget::NewSession
                        | PaletteTarget::ToggleSidebar
                        | PaletteTarget::SchedulePrompt
                        | PaletteTarget::ScheduleCurrentSession
                        | PaletteTarget::ShowTools(_)
                        | PaletteTarget::RunSetup
                        | PaletteTarget::JoinMesh
                        | PaletteTarget::InviteMachine,
                        "Actions",
                    ) => {}
                    (PaletteTarget::SelectTheme, "Actions") => {
                        assert_eq!(entry.label.as_ref(), "Select theme…");
                    }
                    (PaletteTarget::TextSettings, "Actions") => {
                        assert_eq!(entry.label.as_ref(), "Text and fonts…");
                    }
                    _ => panic!(
                        "{} carries the wrong target in {}",
                        entry.label, group.label
                    ),
                }
            }
        }
        // As `on_confirm` sees it: an index path counts into the filtered
        // groups. Filtering down to one command makes (0, 0) that command.
        let found = filter_palette(all, "worktree");
        assert_eq!(group_labels(&found), ["Slash commands"]);
        let targets: Vec<Vec<PaletteTarget>> = found
            .iter()
            .map(|g| g.entries.iter().map(|e| e.target.clone()).collect())
            .collect();
        assert!(matches!(
            targets[0][0],
            PaletteTarget::SlashCommand { ref name, .. } if name == "worktree"
        ));
        // Picking it runs the command rather than another target.
        pick(cx, &rig, targets[0][0].clone());
        assert_eq!(prompts(&sent(&rig)), ["/worktree"]);
    }

    #[gpui_kit::test]
    fn palette_sends_a_command_without_input(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            |_| {},
        );
        let target = target_of(&groups(cx, &rig), "worktree");
        pick(cx, &rig, target);
        assert_eq!(prompts(&sent(&rig)), ["/worktree"]);
        rig.app.read_with(cx, |app, _| {
            assert!(!app.palette_open, "the palette closes")
        });
        // The composer was not touched.
        rig.app.read_with(cx, |app, cx| {
            assert_eq!(app.pane.read(cx).prompt.read(cx).value().as_ref(), "");
        });
    }

    #[gpui_kit::test]
    fn typing_in_the_palette_filters_the_rendered_rows(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            |_| {},
        );
        let total: usize = groups(cx, &rig).iter().map(|g| g.entries.len()).sum();
        let matched = |cx: &mut TestAppContext| {
            rig.app
                .read_with(cx, |app, cx| app.palette.read(cx).matched_count())
        };
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.toggle_palette(super::Scope::Commands, window, cx)
            });
            window.render_frame(cx);
        })
        .unwrap();
        assert_eq!(matched(cx), total, "an empty query lists everything");
        // As typed: the kit reports the query, the app rebuilds its groups.
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.palette
                    .update(cx, |s, cx| s.set_query(">free context", window, cx))
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(matched(cx), 1, "only /compact matches `free context`");
        // Picking the shown row runs the filtered entry, not an unfiltered one.
        let query = rig
            .app
            .read_with(cx, |app, cx| app.palette.read(cx).query(cx).to_string());
        let shown = filter_palette(groups(cx, &rig), super::scope_of(&query).1);
        assert!(matches!(
            shown[0].entries[0].target,
            PaletteTarget::SlashCommand { ref name, .. } if name == "compact"
        ));
    }

    #[gpui_kit::test]
    fn palette_does_not_send_while_the_session_is_not_ready(cx: &mut TestAppContext) {
        let mut view = session_with(two_commands());
        view.loading = true;
        let rig = rig(cx, Page::Session, Some(view), |_| {});
        let all = groups(cx, &rig);
        let target = target_of(&all, "worktree");
        assert!(matches!(
            target,
            PaletteTarget::SlashCommand {
                blocked: Some(Blocked::Loading),
                ..
            }
        ));
        let row = slash_rows(&all)[1];
        assert_eq!(row.description.as_deref(), Some("Session is loading"));
        assert!(row.dim);
        pick(cx, &rig, target);
        assert!(
            sent(&rig).is_empty(),
            "same readiness rule as a typed prompt"
        );
        // Picking it did nothing: the palette stays open.
        rig.app.read_with(cx, |app, _| assert!(app.palette_open));
    }

    #[gpui_kit::test]
    fn palette_disables_commands_while_disconnected(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            |store| {
                store.runtime_mut_for_test("test-agent").connection.state =
                    crate::store::ConnState::Failed("gone".into())
            },
        );
        let all = groups(cx, &rig);
        let rows = slash_rows(&all);
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert!(row.dim);
            assert_eq!(row.description.as_deref(), Some("Agent not connected"));
        }
    }

    #[gpui_kit::test]
    fn palette_runs_an_optional_input_command(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            |_| {},
        );
        let target = target_of(&groups(cx, &rig), "compact");
        pick(cx, &rig, target);
        assert_eq!(prompts(&sent(&rig)), ["/compact"]);
        rig.app.read_with(cx, |app, cx| {
            assert!(!app.palette_open, "the palette closes");
            assert_eq!(app.pane.read(cx).prompt.read(cx).value().as_ref(), "");
        });
    }

    #[gpui_kit::test]
    fn prompt_only_command_is_unavailable_during_a_turn(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(running_session(described_commands())),
            with_turn_control,
        );
        let all = groups(cx, &rig);
        let worktree = slash_rows(&all)
            .into_iter()
            .find(|e| e.label.as_ref() == "worktree…")
            .expect("worktree…");
        assert!(worktree.dim);
        assert_eq!(
            worktree.description.as_deref(),
            Some("Available when the turn ends")
        );
        let compact = slash_rows(&all)
            .into_iter()
            .find(|e| e.label.as_ref() == "compact")
            .expect("compact");
        assert!(!compact.dim);
        assert_eq!(compact.description.as_deref(), Some(COMPACT));
    }

    #[gpui_kit::test]
    fn picking_an_unavailable_command_keeps_the_palette_open(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(running_session(described_commands())),
            with_turn_control,
        );
        open_palette(cx, &rig);
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.palette
                    .update(cx, |s, cx| s.set_query(">worktree", window, cx))
            });
        })
        .unwrap();
        cx.run_until_parked();
        render(cx, &rig);
        // The row the command scope shows for the search.
        let shown = shown_groups(cx, &rig);
        assert_eq!(shown[0].entries[0].label.as_ref(), "worktree…");
        let target = shown[0].entries[0].target.clone();
        pick(cx, &rig, target);
        assert!(sent(&rig).is_empty(), "nothing is sent");
        rig.app.read_with(cx, |app, cx| {
            assert!(app.palette_open, "the palette stays open");
            assert_eq!(app.pane.read(cx).prompt.read(cx).value().as_ref(), "");
        });
    }

    #[gpui_kit::test]
    fn required_input_rows_end_with_an_ellipsis(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(described_commands())),
            |_| {},
        );
        assert_eq!(
            entry_labels(&groups(cx, &rig), "Slash commands"),
            ["compact", "explain…", "worktree…"]
        );
    }

    #[gpui_kit::test]
    fn prompt_commands_are_marked(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(described_commands())),
            |_| {},
        );
        let all = groups(cx, &rig);
        let marks: Vec<Option<&str>> = slash_rows(&all).iter().map(|e| e.mark.as_deref()).collect();
        assert_eq!(marks, [None, Some("Prompt"), None]);
        // A command without a descriptor shows no mark and no source word.
        let rig = rig_plain(cx);
        let all = groups(cx, &rig);
        assert!(slash_rows(&all).iter().all(|e| e.mark.is_none()));
    }

    fn rig_plain(cx: &mut TestAppContext) -> Rig {
        rig(
            cx,
            Page::Session,
            Some(session_with(json!([
                { "name": "review", "description": "Review", "input": { "hint": "[scope]" } },
            ]))),
            |_| {},
        )
    }

    #[gpui_kit::test]
    fn palette_searches_the_source(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(described_commands())),
            |_| {},
        );
        let found = filter_palette(groups(cx, &rig), "project");
        assert_eq!(entry_labels(&found, "Slash commands"), ["explain…"]);
        let found = filter_palette(groups(cx, &rig), "prompt");
        assert!(entry_labels(&found, "Slash commands").contains(&"explain…".to_string()));
        assert!(!entry_labels(&found, "Slash commands").contains(&"compact".to_string()));
    }

    #[gpui_kit::test]
    fn composer_draft_becomes_the_arguments(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(described_commands())),
            |_| {},
        );
        cx.update_window(rig.handle, |_, window, cx| {
            let prompt = rig.app.read(cx).pane.read(cx).prompt.clone();
            prompt.update(cx, |s, cx| s.set_value("closures in Rust", window, cx));
        })
        .unwrap();
        let target = target_of(&groups(cx, &rig), "explain…");
        pick(cx, &rig, target);
        assert!(sent(&rig).is_empty());
        cx.update_window(rig.handle, |_, _, cx| {
            let state = rig.app.read(cx).pane.read(cx).prompt.clone();
            let state = state.read(cx);
            assert_eq!(state.value().as_ref(), "/explain closures in Rust");
            let c = state.cursor_position();
            assert_eq!((c.line, c.character), (0, 25), "cursor at the end");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_path_draft_becomes_the_arguments(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(described_commands())),
            |_| {},
        );
        cx.update_window(rig.handle, |_, window, cx| {
            let prompt = rig.app.read(cx).pane.read(cx).prompt.clone();
            prompt.update(cx, |s, cx| {
                s.set_value("/tmp/build.log is empty", window, cx)
            });
        })
        .unwrap();
        let target = target_of(&groups(cx, &rig), "explain…");
        pick(cx, &rig, target);
        assert!(sent(&rig).is_empty());
        cx.update_window(rig.handle, |_, _, cx| {
            let state = rig.app.read(cx).pane.read(cx).prompt.clone();
            let state = state.read(cx);
            // The path is part of the message, not a command name to replace.
            assert_eq!(state.value().as_ref(), "/explain /tmp/build.log is empty");
            let c = state.cursor_position();
            assert_eq!((c.line, c.character), (0, 32), "cursor at the end");
        })
        .unwrap();
    }

    fn press_tab(cx: &mut TestAppContext, rig: &Rig) {
        cx.update_window(rig.handle, |_, window, cx| window.press("tab", cx))
            .unwrap();
        cx.run_until_parked();
        render(cx, rig);
    }

    /// Open the palette and highlight the row labelled `label`.
    fn highlight_row(cx: &mut TestAppContext, rig: &Rig, label: &str) {
        if !rig.app.read_with(cx, |app, _| app.palette_open) {
            open_palette(cx, rig);
        }
        let shown = filter_palette(groups(cx, rig), "");
        let (section, row) = shown
            .iter()
            .enumerate()
            .find_map(|(s, g)| {
                g.entries
                    .iter()
                    .position(|e| e.label.as_ref() == label)
                    .map(|r| (s, r))
            })
            .unwrap_or_else(|| panic!("no row {label}"));
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.palette.update(cx, |s, cx| {
                    s.set_selected_index(
                        Some(IndexPath::default().section(section).row(row)),
                        window,
                        cx,
                    )
                })
            });
        })
        .unwrap();
        cx.run_until_parked();
        render(cx, rig);
    }

    fn key_hint_shown(cx: &mut TestAppContext, rig: &Rig) -> bool {
        gpui_kit::VisualTestContext::from_window(rig.handle, cx)
            .debug_bounds("palette-key-hint")
            .is_some()
    }

    #[gpui_kit::test]
    fn tab_adds_arguments_to_an_optional_command(cx: &mut TestAppContext) {
        cx.update(super::bind_keys);
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            |_| {},
        );
        highlight_row(cx, &rig, "compact");
        press_tab(cx, &rig);
        assert!(sent(&rig).is_empty(), "nothing is sent");
        rig.app.read_with(cx, |app, cx| {
            assert!(!app.palette_open, "the palette closes");
            assert_eq!(
                app.pane.read(cx).prompt.read(cx).value().as_ref(),
                "/compact "
            );
        });
        assert!(prompt_focused(cx, &rig));
    }

    #[gpui_kit::test]
    fn tab_on_a_command_without_input_does_nothing(cx: &mut TestAppContext) {
        cx.update(super::bind_keys);
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            |_| {},
        );
        highlight_row(cx, &rig, "worktree");
        press_tab(cx, &rig);
        assert!(sent(&rig).is_empty());
        rig.app.read_with(cx, |app, cx| {
            assert!(app.palette_open, "the palette stays open");
            assert_eq!(app.pane.read(cx).prompt.read(cx).value().as_ref(), "");
        });
        // An Actions row: Tab changes nothing either.
        highlight_row(cx, &rig, "New session");
        press_tab(cx, &rig);
        assert!(sent(&rig).is_empty());
        rig.app.read_with(cx, |app, cx| {
            assert!(app.palette_open);
            assert_eq!(app.pane.read(cx).prompt.read(cx).value().as_ref(), "");
        });
    }

    #[gpui_kit::test]
    fn key_hint_shows_for_an_optional_input_command(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            |_| {},
        );
        highlight_row(cx, &rig, "compact");
        assert!(key_hint_shown(cx, &rig));
        highlight_row(cx, &rig, "New session");
        assert!(!key_hint_shown(cx, &rig), "not for a row of another group");
        highlight_row(cx, &rig, "worktree");
        assert!(!key_hint_shown(cx, &rig), "not for a command without input");
    }

    const WORKTREE_SUBS: [(&str, &str); 10] = [
        ("create", "Start an isolated session in a new worktree"),
        (
            "handoff",
            "Hand this session's work to a new isolated session",
        ),
        ("list", "List the worktrees of this checkout"),
        ("status", "Show a worktree's state"),
        ("result", "Show a worktree's result"),
        (
            "publish",
            "Pin a worktree's working state under a result ref",
        ),
        ("merge", "Merge a worktree into its source checkout"),
        ("archive", "Archive a worktree session"),
        ("remove", "Remove a worktree; refuses to drop unsaved work"),
        ("recover", "Finish an interrupted create or remove"),
    ];

    /// `compact`, and `worktree` advertising its ten subcommands.
    fn worktree_commands() -> Value {
        let subcommands: Vec<Value> = WORKTREE_SUBS
            .iter()
            .map(|(name, description)| json!({ "name": name, "description": description }))
            .collect();
        json!([
            { "name": "compact", "description": COMPACT,
              "input": { "hint": "[optional instructions]" },
              "_meta": { "querymt": { "source": "builtin", "effect": "action",
                  "input": "optional", "accepts": ["prompt", "queue"] } } },
            { "name": "worktree", "description": "Work in a git worktree",
              "input": { "hint": "[subcommand]" },
              "_meta": { "querymt": { "source": "builtin", "effect": "action",
                  "input": "required", "accepts": ["prompt"],
                  "subcommands": subcommands } } },
        ])
    }

    fn prompt_value(cx: &mut TestAppContext, rig: &Rig) -> (String, (u32, u32)) {
        rig.app.read_with(cx, |app, cx| {
            let state = app.pane.read(cx).prompt.clone();
            let state = state.read(cx);
            let cursor = state.cursor_position();
            (state.value().to_string(), (cursor.line, cursor.character))
        })
    }

    #[gpui_kit::test]
    fn palette_lists_worktree_subcommands(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(worktree_commands())),
            |_| {},
        );
        let all = groups(cx, &rig);
        let mut expected = vec!["compact".to_owned(), "worktree…".to_owned()];
        expected.extend(
            WORKTREE_SUBS
                .iter()
                .map(|(name, _)| format!("worktree {name}…")),
        );
        assert_eq!(entry_labels(&all, "Slash commands"), expected);
        // Each subcommand shows its description under it, not dimmed.
        let rows = slash_rows(&all);
        for (row, (_, description)) in rows[2..].iter().zip(WORKTREE_SUBS) {
            assert_eq!(row.description.as_deref(), Some(description));
            assert!(!row.dim);
        }
    }

    #[gpui_kit::test]
    fn searching_for_a_subcommand(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(worktree_commands())),
            |_| {},
        );
        let found = filter_palette(groups(cx, &rig), "worktree status");
        assert_eq!(found[0].label, "Slash commands");
        assert_eq!(found[0].entries[0].label.as_ref(), "worktree status…");
    }

    #[gpui_kit::test]
    fn searching_a_subcommands_description(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(worktree_commands())),
            |_| {},
        );
        let found = filter_palette(groups(cx, &rig), "interrupted create");
        assert!(
            entry_labels(&found, "Slash commands").contains(&"worktree recover…".to_owned()),
            "{:?}",
            entry_labels(&found, "Slash commands")
        );
    }

    #[gpui_kit::test]
    fn agent_without_subcommands(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(described_commands())),
            |_| {},
        );
        // `worktree` advertises none: only its own row.
        assert_eq!(
            entry_labels(&groups(cx, &rig), "Slash commands"),
            ["compact", "explain…", "worktree…"]
        );
    }

    #[gpui_kit::test]
    fn picking_a_subcommand_prefills_it(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(worktree_commands())),
            |_| {},
        );
        let target = target_of(&groups(cx, &rig), "worktree list…");
        pick(cx, &rig, target);
        assert!(sent(&rig).is_empty(), "nothing is sent");
        rig.app.read_with(cx, |app, _| {
            assert!(!app.palette_open, "the palette closes")
        });
        assert_eq!(prompt_value(cx, &rig), ("/worktree list ".into(), (0, 15)));
        assert!(prompt_focused(cx, &rig));
    }

    #[gpui_kit::test]
    fn tab_on_a_subcommand_prefills_it(cx: &mut TestAppContext) {
        cx.update(super::bind_keys);
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(worktree_commands())),
            |_| {},
        );
        highlight_row(cx, &rig, "worktree status…");
        press_tab(cx, &rig);
        assert!(sent(&rig).is_empty(), "nothing is sent");
        rig.app.read_with(cx, |app, _| {
            assert!(!app.palette_open, "the palette closes")
        });
        assert_eq!(prompt_value(cx, &rig).0, "/worktree status ");
        assert!(prompt_focused(cx, &rig));
    }

    #[gpui_kit::test]
    fn subcommand_keeps_the_composer_draft(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(worktree_commands())),
            |_| {},
        );
        cx.update_window(rig.handle, |_, window, cx| {
            let prompt = rig.app.read(cx).pane.read(cx).prompt.clone();
            prompt.update(cx, |s, cx| s.set_value("feature-x", window, cx));
        })
        .unwrap();
        let target = target_of(&groups(cx, &rig), "worktree create…");
        pick(cx, &rig, target);
        assert!(sent(&rig).is_empty());
        assert_eq!(
            prompt_value(cx, &rig),
            ("/worktree create feature-x".into(), (0, 26))
        );
    }

    /// A subcommand already typed is replaced, not stacked.
    #[gpui_kit::test]
    fn subcommand_replaces_a_typed_subcommand(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(worktree_commands())),
            |_| {},
        );
        cx.update_window(rig.handle, |_, window, cx| {
            let prompt = rig.app.read(cx).pane.read(cx).prompt.clone();
            prompt.update(cx, |s, cx| s.set_value("/worktree status ws-1", window, cx));
        })
        .unwrap();
        let target = target_of(&groups(cx, &rig), "worktree list…");
        pick(cx, &rig, target);
        assert!(sent(&rig).is_empty());
        assert_eq!(
            prompt_value(cx, &rig),
            ("/worktree list ws-1".into(), (0, 15))
        );
    }

    #[gpui_kit::test]
    fn subcommand_during_a_turn(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(running_session(worktree_commands())),
            with_turn_control,
        );
        let all = groups(cx, &rig);
        let rows: Vec<&PaletteEntry> = slash_rows(&all)
            .into_iter()
            .filter(|e| e.label.starts_with("worktree "))
            .collect();
        assert_eq!(rows.len(), 10);
        for row in &rows {
            assert!(row.dim, "{}", row.label);
            assert_eq!(
                row.description.as_deref(),
                Some("Available when the turn ends")
            );
        }
        let target = target_of(&all, "worktree list…");
        pick(cx, &rig, target);
        assert!(sent(&rig).is_empty(), "nothing is sent");
        rig.app.read_with(cx, |app, _| {
            assert!(app.palette_open, "the palette stays open")
        });
        assert_eq!(prompt_value(cx, &rig).0, "", "the composer is unchanged");
    }

    /// A read-only session (archived, handed off) has no composer: it lists
    /// no commands and sends nothing, whatever reaches `run_slash_command`.
    #[gpui_kit::test]
    fn a_read_only_session_offers_and_sends_no_commands(cx: &mut TestAppContext) {
        let mut view = session_with(two_commands());
        view.access = Some(crate::session::SessionAccess {
            reason: None,
            owner_session_id: None,
        });
        let rig = rig(cx, Page::Session, Some(view), |_| {});
        assert!(!group_labels(&groups(cx, &rig)).contains(&"Slash commands"));
        pick(
            cx,
            &rig,
            PaletteTarget::SlashCommand {
                name: "worktree".into(),
                input: CommandInput::None,
                blocked: None,
            },
        );
        assert!(sent(&rig).is_empty(), "no prompt for a read-only session");
    }

    #[gpui_kit::test]
    fn palette_fills_the_composer_for_a_command_with_input(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(described_commands())),
            |_| {},
        );
        let target = target_of(&groups(cx, &rig), "explain…");
        pick(cx, &rig, target);
        assert!(sent(&rig).is_empty(), "nothing is sent");
        cx.update_window(rig.handle, |_, window, cx| {
            let entity = rig.app.read(cx).pane.read(cx).prompt.clone();
            let state = entity.read(cx);
            assert_eq!(state.value().as_ref(), "/explain ");
            let cursor = state.cursor_position();
            assert_eq!((cursor.line, cursor.character), (0, 9), "cursor at the end");
            let focus = gpui_kit::Focusable::focus_handle(&entity, cx);
            assert!(focus.is_focused(window), "the composer has focus");
        })
        .unwrap();
    }

    fn prompt_focused(cx: &mut TestAppContext, rig: &Rig) -> bool {
        cx.update_window(rig.handle, |_, window, cx| {
            let app = rig.app.read(cx);
            let prompt = if app.page == Page::Session {
                app.pane.read(cx).prompt.clone()
            } else {
                app.prompt.clone()
            };
            gpui_kit::Focusable::focus_handle(&prompt, cx).is_focused(window)
        })
        .unwrap()
    }

    /// Open (or close) the palette in the command scope, where the
    /// palette tests' rows are.
    fn open_palette(cx: &mut TestAppContext, rig: &Rig) {
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.toggle_palette(super::Scope::Commands, window, cx)
            });
            window.render_frame(cx);
        })
        .unwrap();
    }

    /// A shortcut's hint is read from the keymap in the platform's notation.
    #[gpui_kit::test]
    fn shortcut_label_shows_the_bound_key_in_the_platforms_notation(cx: &mut TestAppContext) {
        cx.update(super::bind_keys);
        let rig = rig(cx, Page::Start, None, |_| {});
        let mac = cx.update(|cx| cx.platform_info().is_mac());
        let (model, list) = cx
            .update_window(rig.handle, |_, window, _| {
                (
                    crate::ui::kit::shortcut_label(&super::OpenModelPicker, window),
                    crate::ui::kit::shortcut_label(&super::ToggleSessionSwitcher, window),
                )
            })
            .unwrap();
        // The notation follows the OS the app is built for, the key the
        // platform it believes it runs on.
        let main = match (cfg!(target_os = "macos"), mac) {
            (true, true) => "⌘",
            (true, false) => "⌃",
            (false, true) => "Win+",
            (false, false) => "Ctrl+",
        };
        assert_eq!(model.as_deref(), Some(format!("{main}M").as_str()));
        assert_eq!(list.as_deref(), Some(format!("{main}P").as_str()));
    }

    #[gpui_kit::test]
    fn escape_closes_the_palette_and_focuses_the_prompt(cx: &mut TestAppContext) {
        for page in [Page::Start, Page::Session] {
            let rig = rig(cx, page, Some(session_with(two_commands())), |_| {});
            open_palette(cx, &rig);
            assert!(!prompt_focused(cx, &rig), "the palette's search has focus");
            gpui_kit::VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes("escape");
            rig.app.read_with(cx, |app, _| assert!(!app.palette_open));
            assert!(prompt_focused(cx, &rig), "{page:?}: prompt after Esc");
        }
    }

    #[gpui_kit::test]
    fn toggling_the_palette_off_focuses_the_prompt(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            |_| {},
        );
        open_palette(cx, &rig);
        open_palette(cx, &rig);
        assert!(prompt_focused(cx, &rig));
    }

    #[gpui_kit::test]
    fn picking_a_palette_page_entry_focuses_the_prompt(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            |_| {},
        );
        pick(cx, &rig, PaletteTarget::Page(Page::Start));
        assert!(prompt_focused(cx, &rig), "Start's prompt");
        pick(cx, &rig, PaletteTarget::ToggleSidebar);
        assert!(prompt_focused(cx, &rig), "still the prompt");
    }

    #[gpui_kit::test]
    fn palette_command_is_queued_while_running(cx: &mut TestAppContext) {
        let mut view = session_with(two_commands());
        view.phase = "model".into();
        let rig = rig(cx, Page::Session, Some(view), |store| {
            store
                .runtime_mut_for_test("test-agent")
                .connection
                .capabilities = Some(json!({
                "features": { "steering": true },
                "methods": ["querymt/session/steer", "querymt/session/queue",
                            "querymt/session/runtimeState"],
            }));
        });
        let target = target_of(&groups(cx, &rig), "worktree");
        pick(cx, &rig, target);
        let requests = sent(&rig);
        assert!(prompts(&requests).is_empty(), "not a new prompt");
        let queued: Vec<&Value> = requests
            .iter()
            .filter(|r| r["method"] == "_querymt/session/queue")
            .collect();
        assert_eq!(queued.len(), 1, "{requests:?}");
        assert_eq!(queued[0]["params"]["prompt"][0]["text"], "/worktree");
        assert!(
            requests
                .iter()
                .all(|r| r["method"] != "_querymt/session/steer")
        );
        rig.app.read_with(cx, |app, cx| {
            let view = app.main_view(cx).unwrap();
            assert_eq!(view.pending_inputs.len(), 1);
            assert_eq!(view.pending_inputs[0].delivery, "queue");
            assert_eq!(view.pending_inputs[0].text, "/worktree");
        });
    }

    #[gpui_kit::test]
    fn spec_and_prefixed_names_are_sent_with_one_slash(cx: &mut TestAppContext) {
        // The agent advertises `web` (the spec's form) and `/compact`
        // (QueryMT's old form, and other agents').
        let commands = json!([
            { "name": "web", "description": "Search the web" },
            { "name": "/compact", "description": COMPACT },
        ]);
        let first = rig(
            cx,
            Page::Session,
            Some(session_with(commands.clone())),
            |_| {},
        );
        assert_eq!(
            entry_labels(&groups(cx, &first), "Slash commands"),
            ["web", "compact"]
        );
        // One session per send: a sent prompt starts a turn, and the next
        // pick would (rightly) wait for it.
        for (label, expected) in [("web", "/web"), ("compact", "/compact")] {
            let rig = rig(
                cx,
                Page::Session,
                Some(session_with(commands.clone())),
                |_| {},
            );
            let target = target_of(&groups(cx, &rig), label);
            pick(cx, &rig, target);
            assert_eq!(prompts(&sent(&rig)), [expected]);
        }
        // A target built with a prefixed name is not doubled either.
        let rig = rig(cx, Page::Session, Some(session_with(commands)), |_| {});
        pick(
            cx,
            &rig,
            PaletteTarget::SlashCommand {
                name: "/web".into(),
                input: CommandInput::None,
                blocked: None,
            },
        );
        assert_eq!(prompts(&sent(&rig)), ["/web"]);
    }

    // ---- the theme list (design D12)

    use super::PaletteMode;
    use crate::theme::{ThemeId, palette};
    use gpui_kit::{Modifiers, Rgba, VisualTestContext, point, px};

    /// A theme of the catalogue by key.
    fn id(key: &str) -> ThemeId {
        [true, false]
            .into_iter()
            .map(|dark| ThemeId::resolve(key, dark))
            .find(|id| *id.key() == *key)
            .unwrap_or_else(|| panic!("no theme {key}"))
    }

    /// Where the theme list shows `theme`: the dark group first.
    fn row_of(theme: ThemeId) -> (usize, usize) {
        let dark = theme.dark();
        let row = ThemeId::of_appearance(dark)
            .iter()
            .position(|t| *t == theme)
            .expect("listed");
        (usize::from(!dark), row)
    }

    fn render(cx: &mut TestAppContext, rig: &Rig) {
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
    }

    /// Change preferences and apply them, as the settings page does.
    fn set_prefs(
        cx: &mut TestAppContext,
        rig: &Rig,
        change: impl FnOnce(&mut crate::store::Prefs),
    ) {
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.store.update(cx, |s, cx| s.update_prefs(change, cx));
                app.apply_theme(window, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
    }

    /// Open the palette and pick "Select theme…".
    fn open_themes(cx: &mut TestAppContext, rig: &Rig) {
        open_palette(cx, rig);
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.run_palette(PaletteTarget::SelectTheme, window, cx)
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        // The highlight is set after the list's first frame.
        render(cx, rig);
        render(cx, rig);
    }

    /// Move the highlight to `theme`, as the arrow keys do.
    fn highlight(cx: &mut TestAppContext, rig: &Rig, theme: ThemeId) {
        let (section, row) = row_of(theme);
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.palette.update(cx, |s, cx| {
                    s.set_selected_index(
                        Some(IndexPath::default().section(section).row(row)),
                        window,
                        cx,
                    )
                });
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        render(cx, rig);
    }

    fn shown(cx: &mut TestAppContext) -> ThemeId {
        cx.update(|cx| palette(cx).theme)
    }

    fn pref(cx: &mut TestAppContext, rig: &Rig) -> (Option<bool>, String, String, String) {
        rig.app.read_with(cx, |app, cx| {
            let p = &app.store.read(cx).prefs();
            (
                p.dark,
                p.theme_dark.clone(),
                p.theme_light.clone(),
                p.accent.clone(),
            )
        })
    }

    fn confirm(cx: &mut TestAppContext, rig: &Rig) {
        VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes("enter");
        cx.run_until_parked();
        render(cx, rig);
    }

    use gpui_kit::component::IndexPath;

    #[gpui_kit::test]
    fn select_theme_lists_both_appearances_and_marks_the_shown_one(cx: &mut TestAppContext) {
        let rig = rig(cx, Page::Start, None, |_| {});
        assert!(
            entry_labels(&groups(cx, &rig), "Actions")
                .iter()
                .any(|l| l == "Select theme…")
        );
        set_prefs(cx, &rig, |p| {
            p.dark = Some(true);
            p.theme_dark = "tokyo-night".into();
        });
        open_themes(cx, &rig);
        let all = groups(cx, &rig);
        assert_eq!(group_labels(&all), ["Dark themes", "Light themes"]);
        assert_eq!(entry_labels(&all, "Dark themes").len(), 33);
        assert_eq!(entry_labels(&all, "Light themes").len(), 17);
        let checked: Vec<String> = all
            .iter()
            .flat_map(|g| &g.entries)
            .filter(|e| e.checked)
            .map(|e| e.label.to_string())
            .collect();
        assert_eq!(checked, ["Tokyo Night"]);
        let selected = rig
            .app
            .read_with(cx, |app, cx| app.palette.read(cx).selected_index())
            .expect("a row is highlighted");
        assert_eq!(
            (selected.section, selected.row),
            row_of(id("tokyo-night")),
            "Tokyo Night is highlighted"
        );
    }

    #[gpui_kit::test]
    fn moving_the_highlight_previews_without_saving(cx: &mut TestAppContext) {
        let rig = rig(cx, Page::Start, None, |_| {});
        set_prefs(cx, &rig, |p| {
            p.dark = Some(true);
            p.theme_dark = "tokyo-night".into();
        });
        let before = pref(cx, &rig);
        open_themes(cx, &rig);
        assert_eq!(shown(cx), id("tokyo-night"));
        highlight(cx, &rig, id("catppuccin-mocha"));
        assert_eq!(shown(cx), id("catppuccin-mocha"), "previewed");
        assert_eq!(pref(cx, &rig), before, "nothing saved");
    }

    #[gpui_kit::test]
    fn confirming_a_theme_of_the_shown_appearance_keeps_the_mode(cx: &mut TestAppContext) {
        // Dark mode, a dark theme.
        let rig_dark = rig(cx, Page::Start, None, |_| {});
        set_prefs(cx, &rig_dark, |p| p.dark = Some(true));
        open_themes(cx, &rig_dark);
        highlight(cx, &rig_dark, id("one-dark"));
        confirm(cx, &rig_dark);
        let (mode, dark, light, _) = pref(cx, &rig_dark);
        assert_eq!(
            (mode, dark.as_str(), light.as_str()),
            (Some(true), "one-dark", "")
        );
        assert_eq!(shown(cx), id("one-dark"));
        rig_dark.app.read_with(cx, |app, _| {
            assert!(!app.palette_open);
            assert_eq!(app.palette_mode, PaletteMode::Search);
        });

        // System mode: the theme of the desktop's appearance. The test
        // platform's desktop appearance is whatever the window reports.
        let rig_system = rig(cx, Page::Start, None, |_| {});
        set_prefs(cx, &rig_system, |p| p.dark = None);
        let desktop_dark = cx
            .update_window(rig_system.handle, |_, window, _| {
                matches!(
                    window.appearance(),
                    gpui_kit::WindowAppearance::Dark | gpui_kit::WindowAppearance::VibrantDark
                )
            })
            .unwrap();
        let key = if desktop_dark {
            "one-dark"
        } else {
            "one-light"
        };
        open_themes(cx, &rig_system);
        highlight(cx, &rig_system, id(key));
        confirm(cx, &rig_system);
        let (mode, dark, light, _) = pref(cx, &rig_system);
        assert_eq!(mode, None, "System stays System");
        // Saved as the theme of its appearance, and only that one.
        let (saved, other) = if desktop_dark {
            (dark, light)
        } else {
            (light, dark)
        };
        assert_eq!((saved.as_str(), other.as_str()), (key, ""));
        assert_eq!(shown(cx), id(key));
    }

    #[gpui_kit::test]
    fn confirming_a_theme_of_the_other_appearance_switches_the_mode(cx: &mut TestAppContext) {
        let rig = rig(cx, Page::Start, None, |_| {});
        set_prefs(cx, &rig, |p| {
            p.dark = Some(true);
            p.theme_dark = "tokyo-night".into();
        });
        open_themes(cx, &rig);
        highlight(cx, &rig, id("solarized-light"));
        confirm(cx, &rig);
        let (mode, dark, light, _) = pref(cx, &rig);
        assert_eq!(mode, Some(false), "the mode follows the theme");
        assert_eq!(light, "solarized-light");
        assert_eq!(dark, "tokyo-night", "the dark theme is untouched");
        assert_eq!(shown(cx), id("solarized-light"));
    }

    #[gpui_kit::test]
    fn closing_without_confirming_restores_the_theme(cx: &mut TestAppContext) {
        for closer in ["escape", "toggle", "scrim"] {
            let rig = rig(cx, Page::Start, None, |_| {});
            set_prefs(cx, &rig, |p| {
                p.dark = Some(true);
                p.theme_dark = "tokyo-night".into();
            });
            let before = pref(cx, &rig);
            open_themes(cx, &rig);
            highlight(cx, &rig, id("ayu-mirage"));
            assert_eq!(shown(cx), id("ayu-mirage"), "{closer}: previewed");
            match closer {
                "escape" => {
                    VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes("escape")
                }
                "toggle" => cx
                    .update_window(rig.handle, |_, window, cx| {
                        rig.app.update(cx, |app, cx| {
                            app.toggle_palette(super::Scope::Commands, window, cx)
                        })
                    })
                    .unwrap(),
                _ => VisualTestContext::from_window(rig.handle, cx)
                    .simulate_click(point(px(8.), px(300.)), Modifiers::none()),
            }
            cx.run_until_parked();
            render(cx, &rig);
            assert_eq!(shown(cx), id("tokyo-night"), "{closer}: restored");
            assert_eq!(pref(cx, &rig), before, "{closer}: nothing saved");
            rig.app.read_with(cx, |app, _| {
                assert!(!app.palette_open, "{closer}: closed");
                assert_eq!(app.palette_mode, PaletteMode::Search, "{closer}");
            });
        }
    }

    #[gpui_kit::test]
    fn typing_filters_the_theme_list(cx: &mut TestAppContext) {
        let rig = rig(cx, Page::Start, None, |_| {});
        set_prefs(cx, &rig, |p| {
            p.dark = Some(true);
            p.theme_dark = "tokyo-night".into();
        });
        open_themes(cx, &rig);
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.palette
                    .update(cx, |s, cx| s.set_query("gruv", window, cx))
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        render(cx, &rig);
        let found = rig.app.read_with(cx, |app, cx| {
            let query = app.palette.read(cx).query(cx).to_string();
            filter_palette(app.palette_groups(cx), &query)
        });
        let labels: Vec<String> = found
            .iter()
            .flat_map(|g| &g.entries)
            .map(|e| e.label.to_string())
            .collect();
        assert_eq!(labels.len(), 5, "{labels:?}");
        assert!(
            labels.iter().all(|l| l.starts_with("Gruvbox")),
            "{labels:?}"
        );
        // The highlight moved to a Gruvbox row, and that theme is shown.
        assert!(
            shown(cx).label().starts_with("Gruvbox"),
            "{}",
            shown(cx).label()
        );
    }

    #[gpui_kit::test]
    fn the_accent_choice_is_kept(cx: &mut TestAppContext) {
        let rig = rig(cx, Page::Start, None, |_| {});
        set_prefs(cx, &rig, |p| {
            p.dark = Some(true);
            p.accent = "blue".into();
        });
        let blue: gpui_kit::Hsla = gpui_kit::rgb(0x60a5fa).into();
        let is_blue = |cx: &mut TestAppContext| {
            let (a, b) = (
                Rgba::from(cx.update(|cx| palette(cx).accent)),
                Rgba::from(blue),
            );
            (a.r - b.r).abs() < 2e-3 && (a.g - b.g).abs() < 2e-3 && (a.b - b.b).abs() < 2e-3
        };
        assert!(is_blue(cx), "blue before");
        open_themes(cx, &rig);
        highlight(cx, &rig, id("gruvbox-dark"));
        assert_eq!(shown(cx), id("gruvbox-dark"));
        assert!(is_blue(cx), "blue while previewing");
        confirm(cx, &rig);
        assert!(is_blue(cx), "blue after confirming");
        assert_eq!(pref(cx, &rig).3, "blue");
    }

    // ---- scopes: `command-palette` and the `slash-commands` delta ----

    use super::{Scope, scope_of};
    use crate::session::open::SessionKey;
    use crate::store::SessionSummary;

    #[test]
    fn scope_of_cases() {
        let cases = [
            ("", Scope::Sessions, ""),
            ("foo", Scope::Sessions, "foo"),
            (">", Scope::Commands, ""),
            (">foo", Scope::Commands, "foo"),
            (" > foo", Scope::Commands, "foo"),
            ("/", Scope::Slash, ""),
            ("/foo", Scope::Slash, "foo"),
            ("> /foo", Scope::Slash, "foo"),
            (">/", Scope::Slash, ""),
            ("a>b", Scope::Sessions, "a>b"),
            ("a/b", Scope::Sessions, "a/b"),
        ];
        for (query, scope, text) in cases {
            assert_eq!(scope_of(query), (scope, text), "{query:?}");
        }
    }

    /// A top-level, open session of "test-agent" in `/work/<ws>`.
    fn summary(id: &str, title: &str, ws: &str, updated: &str) -> SessionSummary {
        SessionSummary {
            agent_id: "test-agent".into(),
            id: id.into(),
            cwd: format!("/work/{ws}"),
            title: title.into(),
            updated_at: updated.into(),
            phase: "idle".into(),
            root: true,
            open: true,
            lifecycle_known: true,
            ..Default::default()
        }
    }

    /// A rig with the key bindings and `sessions` listed by "test-agent".
    fn rig_with(
        cx: &mut TestAppContext,
        page: Page,
        view: Option<SessionView>,
        sessions: Vec<SessionSummary>,
    ) -> Rig {
        cx.update(super::bind_keys);
        rig(cx, page, view, |store| {
            store.runtime_mut_for_test("test-agent").catalog.sessions = sessions;
        })
    }

    /// Press the palette shortcut of the platform: Cmd/Ctrl+P, with Shift
    /// for the command scope.
    fn press_shortcut(cx: &mut TestAppContext, rig: &Rig, commands: bool) {
        let main = if cx.update(|cx| cx.platform_info().is_mac()) {
            "cmd"
        } else {
            "ctrl"
        };
        let keys = if commands {
            format!("{main}-shift-p")
        } else {
            format!("{main}-p")
        };
        VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes(&keys);
        cx.run_until_parked();
        render(cx, rig);
    }

    fn type_text(cx: &mut TestAppContext, rig: &Rig, text: &str) {
        VisualTestContext::from_window(rig.handle, cx).simulate_input(text);
        cx.run_until_parked();
        render(cx, rig);
    }

    fn keys(cx: &mut TestAppContext, rig: &Rig, keys: &str) {
        VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes(keys);
        cx.run_until_parked();
        render(cx, rig);
    }

    fn query_of(cx: &mut TestAppContext, rig: &Rig) -> String {
        rig.app
            .read_with(cx, |app, cx| app.palette.read(cx).query(cx).to_string())
    }

    fn is_open(cx: &mut TestAppContext, rig: &Rig) -> bool {
        rig.app.read_with(cx, |app, _| app.palette_open)
    }

    /// The groups the open palette shows for its search.
    fn shown_groups(cx: &mut TestAppContext, rig: &Rig) -> Vec<PaletteGroup> {
        rig.app.read_with(cx, |app, cx| {
            let query = app.palette.read(cx).query(cx).to_string();
            app.scoped_groups(&query, cx)
        })
    }

    /// Every shown row's label, group by group.
    fn shown_labels(cx: &mut TestAppContext, rig: &Rig) -> Vec<String> {
        shown_groups(cx, rig)
            .iter()
            .flat_map(|g| g.entries.iter().map(|e| e.label.to_string()))
            .collect()
    }

    /// Label of the highlighted row.
    fn highlighted_label(cx: &mut TestAppContext, rig: &Rig) -> Option<String> {
        let ix = rig
            .app
            .read_with(cx, |app, cx| app.palette.read(cx).selected_index())?;
        shown_groups(cx, rig)
            .get(ix.section)?
            .entries
            .get(ix.row)
            .map(|e| e.label.to_string())
    }

    fn drawn_rows(cx: &mut TestAppContext, rig: &Rig) -> usize {
        rig.app
            .read_with(cx, |app, cx| app.palette.read(cx).matched_count())
    }

    fn selector_shown(cx: &mut TestAppContext, rig: &Rig, selector: &'static str) -> bool {
        VisualTestContext::from_window(rig.handle, cx)
            .debug_bounds(selector)
            .is_some()
    }

    /// The empty-state line the footer shows (`palette-empty`).
    fn empty_text(cx: &mut TestAppContext, rig: &Rig) -> Option<&'static str> {
        rig.app.read_with(cx, |app, cx| {
            let query = app.palette.read(cx).query(cx).to_string();
            let (scope, text) = scope_of(&query);
            let has_rows = !app.scoped_groups(&query, cx).is_empty();
            app.empty_line(scope, text, has_rows, cx)
        })
    }

    fn main_session(cx: &mut TestAppContext, rig: &Rig) -> Option<SessionKey> {
        rig.app.read_with(cx, |app, cx| app.main_key(cx))
    }

    /// Show `id` in the main window, as the sidebar or the palette does.
    fn show(cx: &mut TestAppContext, rig: &Rig, id: &str) {
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.open_session("test-agent", id, "/work/w", id, cx)
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        render(cx, rig);
    }

    fn go_to(cx: &mut TestAppContext, rig: &Rig, page: Page) {
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| app.go(page, cx));
            window.render_frame(cx);
        })
        .unwrap();
        render(cx, rig);
    }

    fn is_session_group(groups: &[PaletteGroup]) -> bool {
        groups.iter().all(|g| g.label == "Sessions")
            && groups
                .iter()
                .flat_map(|g| &g.entries)
                .all(|e| matches!(e.target, PaletteTarget::Session(_)))
    }

    #[gpui_kit::test]
    fn open_the_session_scope(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Start,
            None,
            vec![summary("a", "Alpha", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, false);
        assert!(is_open(cx, &rig));
        assert_eq!(query_of(cx, &rig), "");
        let groups = shown_groups(cx, &rig);
        assert_eq!(group_labels(&groups), ["Sessions"]);
        assert!(is_session_group(&groups));
        assert_eq!(drawn_rows(cx, &rig), 1);
    }

    #[gpui_kit::test]
    fn open_the_command_scope(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Start,
            None,
            vec![summary("a", "Alpha", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, true);
        assert!(is_open(cx, &rig));
        assert_eq!(query_of(cx, &rig), ">");
        assert_eq!(group_labels(&shown_groups(cx, &rig)), ["Actions", "Go to"]);
        // The cursor is after the `>` with nothing selected: typing goes
        // after it (task 1.3).
        type_text(cx, &rig, "side");
        assert_eq!(query_of(cx, &rig), ">side");
    }

    #[gpui_kit::test]
    fn same_shortcut_closes_the_palette(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            Vec::new(),
        );
        press_shortcut(cx, &rig, true);
        assert!(is_open(cx, &rig));
        assert!(!prompt_focused(cx, &rig));
        press_shortcut(cx, &rig, true);
        assert!(!is_open(cx, &rig));
        assert!(prompt_focused(cx, &rig), "the composer has the keyboard");
        // The session shortcut closes its own scope too.
        press_shortcut(cx, &rig, false);
        assert!(is_open(cx, &rig));
        press_shortcut(cx, &rig, false);
        assert!(!is_open(cx, &rig));
        assert!(prompt_focused(cx, &rig));
    }

    #[gpui_kit::test]
    fn other_shortcut_switches_the_scope(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Start,
            None,
            vec![summary("a", "Alpha", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, true);
        type_text(cx, &rig, "side");
        assert_eq!(query_of(cx, &rig), ">side");
        press_shortcut(cx, &rig, false);
        assert!(is_open(cx, &rig), "the palette stays open");
        assert_eq!(query_of(cx, &rig), "");
        assert!(is_session_group(&shown_groups(cx, &rig)));
        // And back: the command scope with only its prefix.
        press_shortcut(cx, &rig, true);
        assert!(is_open(cx, &rig));
        assert_eq!(query_of(cx, &rig), ">");
    }

    #[gpui_kit::test]
    fn shortcut_closes_the_theme_list(cx: &mut TestAppContext) {
        for commands in [false, true] {
            let rig = rig_with(cx, Page::Start, None, Vec::new());
            set_prefs(cx, &rig, |p| {
                p.dark = Some(true);
                p.theme_dark = "tokyo-night".into();
            });
            open_themes(cx, &rig);
            highlight(cx, &rig, id("ayu-mirage"));
            assert_eq!(shown(cx), id("ayu-mirage"), "previewed");
            press_shortcut(cx, &rig, commands);
            assert!(!is_open(cx, &rig), "commands={commands}: closed");
            assert_eq!(shown(cx), id("tokyo-night"), "commands={commands}");
        }
    }

    #[gpui_kit::test]
    fn typing_the_command_prefix(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Start,
            None,
            vec![summary("a", "Alpha", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, false);
        assert!(is_session_group(&shown_groups(cx, &rig)));
        type_text(cx, &rig, ">");
        let groups = shown_groups(cx, &rig);
        assert_eq!(group_labels(&groups), ["Actions", "Go to"]);
        assert!(!entry_labels(&groups, "Actions").is_empty());
    }

    #[gpui_kit::test]
    fn deleting_the_prefix_returns_to_sessions(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Start,
            None,
            vec![summary("a", "Alpha", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, true);
        assert_eq!(group_labels(&shown_groups(cx, &rig)), ["Actions", "Go to"]);
        keys(cx, &rig, "backspace");
        assert_eq!(query_of(cx, &rig), "");
        assert!(is_session_group(&shown_groups(cx, &rig)));
        assert_eq!(shown_labels(cx, &rig), ["Alpha"]);
    }

    #[gpui_kit::test]
    fn slash_after_the_command_prefix(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            vec![summary("a", "compact notes", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, true);
        type_text(cx, &rig, " /comp");
        assert_eq!(query_of(cx, &rig), "> /comp");
        let groups = shown_groups(cx, &rig);
        assert_eq!(group_labels(&groups), ["Slash commands"]);
        assert_eq!(entry_labels(&groups, "Slash commands")[0], "compact");
    }

    #[gpui_kit::test]
    fn the_prefix_is_not_matched(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Start,
            None,
            vec![summary("a", "A > B comparison", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, false);
        type_text(cx, &rig, ">sidebar");
        let groups = shown_groups(cx, &rig);
        assert_eq!(group_labels(&groups)[0], "Actions");
        assert_eq!(groups[0].entries[0].label.as_ref(), "Toggle sidebar");
        assert!(!group_labels(&groups).contains(&"Sessions"));
    }

    #[gpui_kit::test]
    fn a_session_title_does_not_hide_a_command(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Session,
            Some(session_with(worktree_commands())),
            vec![summary(
                "a",
                "create worktree for the parser",
                "w",
                "2026-01-01",
            )],
        );
        press_shortcut(cx, &rig, true);
        type_text(cx, &rig, "worktree create");
        let groups = shown_groups(cx, &rig);
        assert_eq!(groups[0].entries[0].label.as_ref(), "worktree create…");
        assert!(!group_labels(&groups).contains(&"Sessions"));
    }

    #[gpui_kit::test]
    fn a_session_never_outranks_a_command(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            vec![summary("a", "compact the journal", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, true);
        type_text(cx, &rig, "compact");
        let groups = shown_groups(cx, &rig);
        assert_eq!(group_labels(&groups)[0], "Slash commands");
        assert_eq!(groups[0].entries[0].label.as_ref(), "compact");
        assert!(!group_labels(&groups).contains(&"Sessions"));
    }

    #[gpui_kit::test]
    fn command_scope_with_no_search(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            vec![summary("a", "Alpha", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, true);
        assert_eq!(
            group_labels(&shown_groups(cx, &rig)),
            ["Actions", "Slash commands", "Go to"]
        );
    }

    #[gpui_kit::test]
    fn slash_scope_lists_commands_only(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            vec![summary("a", "Alpha", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, false);
        type_text(cx, &rig, "/");
        let groups = shown_groups(cx, &rig);
        assert_eq!(group_labels(&groups), ["Slash commands"]);
        let labels = shown_labels(cx, &rig);
        assert!(labels.contains(&"compact".to_string()));
        assert!(!labels.contains(&"New session".to_string()));
        assert!(!labels.contains(&"Agents".to_string()));
        assert!(!labels.contains(&"Alpha".to_string()));
    }

    #[gpui_kit::test]
    fn subcommand_found_by_its_words(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Session,
            Some(session_with(worktree_commands())),
            vec![summary("a", "create worktree", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, false);
        type_text(cx, &rig, "/worktree cre");
        assert_eq!(
            highlighted_label(cx, &rig).as_deref(),
            Some("worktree create…")
        );
        keys(cx, &rig, "enter");
        assert!(!is_open(cx, &rig), "the palette closes");
        assert_eq!(prompt_value(cx, &rig).0, "/worktree create ");
        assert!(prompt_focused(cx, &rig));
    }

    #[gpui_kit::test]
    fn palette_rows_are_built_once_per_frame(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            |_| {},
        );
        open_palette(cx, &rig);
        render(cx, &rig);
        let builds = || super::PALETTE_BUILDS.with(|n| n.get());
        // One frame builds the rows once.
        let before = builds();
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(builds(), before + 1, "one build per frame");
        // One keystroke, then Tab: Tab and the theme preview read the rows
        // of the last frame and build nothing.
        type_text(cx, &rig, "c");
        let typed = builds();
        assert!(typed > before);
        rig.app.update(cx, |app, cx| {
            let _ = app.highlighted_target(cx);
            app.sync_theme_preview(cx);
        });
        assert_eq!(builds(), typed, "no build outside a frame");
        press_tab(cx, &rig);
        assert!(builds() <= typed + 2, "Tab costs at most its frames");
    }

    #[gpui_kit::test]
    fn slash_scope_without_a_session(cx: &mut TestAppContext) {
        let rig = rig_with(cx, Page::Start, None, Vec::new());
        press_shortcut(cx, &rig, false);
        type_text(cx, &rig, "/");
        assert_eq!(
            empty_text(cx, &rig),
            Some("Slash commands need an open session.")
        );
        assert!(selector_shown(cx, &rig, "palette-empty"));
        assert_eq!(drawn_rows(cx, &rig), 0);
    }

    #[gpui_kit::test]
    fn slash_scope_with_a_session_without_commands(cx: &mut TestAppContext) {
        let rig = rig_with(cx, Page::Session, Some(session_with(json!([]))), Vec::new());
        press_shortcut(cx, &rig, false);
        type_text(cx, &rig, "/");
        assert_eq!(empty_text(cx, &rig), Some("This session has no commands."));
        assert!(selector_shown(cx, &rig, "palette-empty"));
        assert_eq!(drawn_rows(cx, &rig), 0);
    }

    /// The session page before its session is open (a launch in progress):
    /// there is no session to have commands.
    #[gpui_kit::test]
    fn slash_scope_while_a_session_launches(cx: &mut TestAppContext) {
        let rig = rig_with(cx, Page::Session, None, Vec::new());
        press_shortcut(cx, &rig, false);
        type_text(cx, &rig, "/");
        assert_eq!(
            empty_text(cx, &rig),
            Some("Slash commands need an open session.")
        );
    }

    // ---- the session scope ----

    #[gpui_kit::test]
    fn sessions_only(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Session,
            Some(session_with(two_commands())),
            vec![
                summary("a", "Alpha", "w", "2026-01-01"),
                summary("b", "Beta", "w", "2026-01-02"),
            ],
        );
        press_shortcut(cx, &rig, false);
        assert!(is_session_group(&shown_groups(cx, &rig)));
        let labels = shown_labels(cx, &rig);
        assert!(!labels.contains(&"New session".to_string()));
        assert!(!labels.contains(&"compact".to_string()));
        assert_eq!(drawn_rows(cx, &rig), labels.len());
    }

    #[gpui_kit::test]
    fn session_outside_the_sidebar_is_listed(cx: &mut TestAppContext) {
        // The sidebar lists pinned and open sessions; a resolved one is not
        // among them.
        let mut resolved = summary("a", "Quarterly roadmap", "w", "2026-01-01");
        resolved.open = false;
        resolved.resolved = true;
        let rig = rig_with(cx, Page::Start, None, vec![resolved]);
        let in_sidebar = rig
            .app
            .read_with(cx, |app, cx| app.sidebar_sessions(cx).len());
        assert_eq!(in_sidebar, 0, "the sidebar does not show it");
        press_shortcut(cx, &rig, false);
        type_text(cx, &rig, "roadm");
        assert_eq!(shown_labels(cx, &rig), ["Quarterly roadmap"]);
    }

    #[gpui_kit::test]
    fn archived_session_is_marked(cx: &mut TestAppContext) {
        let mut old = summary("a", "Old spike", "w", "2026-01-01");
        old.open = false;
        old.archived = true;
        let mut done = summary("b", "Done spike", "w", "2026-01-02");
        done.open = false;
        done.resolved = true;
        let rig = rig_with(cx, Page::Start, None, vec![old, done]);
        press_shortcut(cx, &rig, false);
        type_text(cx, &rig, "spike");
        let groups = shown_groups(cx, &rig);
        let mark = |title: &str| {
            groups[0]
                .entries
                .iter()
                .find(|e| e.label.as_ref() == title)
                .and_then(|e| e.mark.clone())
                .map(|m| m.to_string())
        };
        assert_eq!(mark("Old spike").as_deref(), Some("Archived"));
        assert_eq!(mark("Done spike").as_deref(), Some("Resolved"));
        assert!(groups[0].entries.iter().all(|e| !e.dim), "rows open");
    }

    #[gpui_kit::test]
    fn a_running_session_shows_the_sidebars_spinner(cx: &mut TestAppContext) {
        let mut busy = summary("a", "Busy spike", "w", "2026-01-02");
        busy.phase = "running".into();
        let idle = summary("b", "Idle spike", "w", "2026-01-01");
        let rig = rig_with(cx, Page::Start, None, vec![busy, idle]);
        press_shortcut(cx, &rig, false);
        type_text(cx, &rig, "spike");
        let groups = shown_groups(cx, &rig);
        let busy_of = |title: &str| {
            groups[0]
                .entries
                .iter()
                .find(|e| e.label.as_ref() == title)
                .map(|e| e.busy.is_some())
        };
        assert_eq!(busy_of("Busy spike"), Some(true));
        assert_eq!(busy_of("Idle spike"), Some(false));
    }

    #[gpui_kit::test]
    fn agent_named_with_two_agents(cx: &mut TestAppContext) {
        cx.update(super::bind_keys);
        let rig = rig(cx, Page::Start, None, |store| {
            store.runtime_mut_for_test("test-agent").catalog.sessions =
                vec![summary("a", "First", "querymt", "2026-01-01")];
            store.configs_mut().push(crate::store::AgentConfig {
                id: "second".into(),
                name: "Second agent".into(),
                endpoint: crate::store::Endpoint::Process {
                    command: String::new(),
                },
                auto_start: false,
                host_managed: false,
            });
            let rt = store.runtime_mut_for_test("second");
            rt.connection.state = crate::store::ConnState::Connected;
            let mut other = summary("b", "Second", "querymt", "2026-01-02");
            other.agent_id = "second".into();
            rt.catalog.sessions = vec![other];
        });
        press_shortcut(cx, &rig, false);
        let groups = shown_groups(cx, &rig);
        let described: Vec<String> = groups[0]
            .entries
            .iter()
            .map(|e| e.description.clone().unwrap().to_string())
            .collect();
        assert_eq!(described.len(), 2);
        assert!(described.contains(&"querymt · Test agent".to_string()));
        assert!(described.contains(&"querymt · Second agent".to_string()));
    }

    /// With one agent the description is the workspace alone.
    #[gpui_kit::test]
    fn one_agent_is_not_named(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Start,
            None,
            vec![summary("a", "First", "querymt", "2026-01-01")],
        );
        press_shortcut(cx, &rig, false);
        let entry = &shown_groups(cx, &rig)[0].entries[0];
        assert_eq!(entry.description.as_deref(), Some("querymt"));
    }

    #[gpui_kit::test]
    fn most_recently_shown_first(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Sessions,
            None,
            vec![
                summary("a", "Alpha", "w", "2026-01-01"),
                summary("b", "Beta", "w", "2026-01-02"),
                summary("c", "Gamma", "w", "2026-01-03"),
            ],
        );
        show(cx, &rig, "a");
        show(cx, &rig, "b");
        show(cx, &rig, "a");
        go_to(cx, &rig, Page::Sessions);
        press_shortcut(cx, &rig, false);
        let labels = shown_labels(cx, &rig);
        assert_eq!(&labels[..2], ["Alpha", "Beta"], "{labels:?}");
        assert_eq!(labels[2], "Gamma");
    }

    #[gpui_kit::test]
    fn order_after_a_restart(cx: &mut TestAppContext) {
        cx.update(super::bind_keys);
        let rig = rig(cx, Page::Sessions, None, |store| {
            store.runtime_mut_for_test("test-agent").catalog.sessions = vec![
                summary("a", "Alpha", "w", "2026-01-04"),
                summary("b", "Beta", "w", "2026-01-03"),
                summary("c", "Gamma", "w", "2026-01-02"),
                summary("d", "Delta", "w", "2026-01-01"),
            ];
            store.prefs_mut().recent_sessions = vec![
                ("test-agent".into(), "c".into()),
                ("test-agent".into(), "d".into()),
            ];
        });
        press_shortcut(cx, &rig, false);
        assert_eq!(
            shown_labels(cx, &rig),
            ["Gamma", "Delta", "Alpha", "Beta"],
            "recent list first, then the last update"
        );
    }

    #[gpui_kit::test]
    fn open_sessions_precede_archived_ones(cx: &mut TestAppContext) {
        let mut archived = summary("a", "Alpha", "w", "2026-01-09");
        archived.open = false;
        archived.archived = true;
        let rig = rig_with(
            cx,
            Page::Sessions,
            None,
            vec![archived, summary("b", "Beta", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, false);
        assert_eq!(shown_labels(cx, &rig), ["Beta", "Alpha"]);
    }

    #[gpui_kit::test]
    fn more_sessions_than_rows(cx: &mut TestAppContext) {
        let sessions = (0..80)
            .map(|i| {
                summary(
                    &format!("s{i:02}"),
                    &format!("Task number{i:02}"),
                    "w",
                    &format!("2026-02-{:02}", 80 - i),
                )
            })
            .collect();
        let rig = rig_with(cx, Page::Sessions, None, sessions);
        press_shortcut(cx, &rig, false);
        assert_eq!(shown_labels(cx, &rig).len(), 50);
        // The oldest session is not among them, and a search finds it.
        assert!(!shown_labels(cx, &rig).contains(&"Task number79".to_string()));
        type_text(cx, &rig, "number79");
        assert_eq!(shown_labels(cx, &rig)[0], "Task number79");
    }

    #[gpui_kit::test]
    fn title_before_workspace(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Sessions,
            None,
            vec![
                summary("a", "Landing page", "mesh", "2026-01-09"),
                summary("b", "Fix the mesh relay", "website", "2026-01-01"),
            ],
        );
        press_shortcut(cx, &rig, false);
        type_text(cx, &rig, "mesh");
        assert_eq!(
            shown_labels(cx, &rig),
            ["Fix the mesh relay", "Landing page"]
        );
    }

    #[gpui_kit::test]
    fn equal_matches_keep_the_recent_order(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Sessions,
            None,
            vec![
                summary("a", "Review A", "w", "2026-01-09"),
                summary("b", "Review B", "w", "2026-01-01"),
            ],
        );
        show(cx, &rig, "b");
        go_to(cx, &rig, Page::Sessions);
        press_shortcut(cx, &rig, false);
        type_text(cx, &rig, "review");
        assert_eq!(shown_labels(cx, &rig), ["Review B", "Review A"]);
    }

    #[gpui_kit::test]
    fn no_session_matches(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Sessions,
            None,
            vec![summary("a", "Alpha", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, false);
        type_text(cx, &rig, "zzzqqq");
        assert_eq!(drawn_rows(cx, &rig), 0);
        let line = empty_text(cx, &rig).expect("an empty-state line");
        assert!(line.contains("No session matches") && line.contains('>'));
        assert!(selector_shown(cx, &rig, "palette-empty"));
    }

    #[gpui_kit::test]
    fn return_to_the_previous_session(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Sessions,
            None,
            vec![
                summary("a", "Alpha", "w", "2026-01-01"),
                summary("b", "Beta", "w", "2026-01-02"),
            ],
        );
        show(cx, &rig, "a");
        show(cx, &rig, "b");
        assert_eq!(
            main_session(cx, &rig),
            Some(SessionKey::new("test-agent", "b"))
        );
        press_shortcut(cx, &rig, false);
        assert_eq!(highlighted_label(cx, &rig).as_deref(), Some("Alpha"));
        keys(cx, &rig, "enter");
        assert!(!is_open(cx, &rig));
        assert_eq!(
            main_session(cx, &rig),
            Some(SessionKey::new("test-agent", "a"))
        );
    }

    #[gpui_kit::test]
    fn no_session_shown(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Sessions,
            None,
            vec![
                summary("a", "Alpha", "w", "2026-01-01"),
                summary("b", "Beta", "w", "2026-01-02"),
            ],
        );
        show(cx, &rig, "b");
        go_to(cx, &rig, Page::Start);
        press_shortcut(cx, &rig, false);
        assert_eq!(highlighted_label(cx, &rig).as_deref(), Some("Beta"));
    }

    #[gpui_kit::test]
    fn only_the_shown_session(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Sessions,
            None,
            vec![summary("a", "Alpha", "w", "2026-01-01")],
        );
        show(cx, &rig, "a");
        press_shortcut(cx, &rig, false);
        assert_eq!(highlighted_label(cx, &rig).as_deref(), Some("Alpha"));
    }

    /// A session-row highlight not drawn yet does not carry over when the
    /// search leaves the empty session scope before the next frame.
    #[gpui_kit::test]
    fn a_pending_session_highlight_does_not_carry_over(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Sessions,
            None,
            vec![summary("a", "Alpha", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, false);
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.set_palette_query("", window, cx);
                assert!(app.palette_highlight.is_some(), "set for the empty scope");
                app.set_palette_query(">", window, cx);
                assert_eq!(app.palette_highlight, None, "dropped on leaving it");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_search_highlights_the_first_row(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Sessions,
            None,
            vec![
                summary("a", "Review one", "w", "2026-01-01"),
                summary("b", "Review two", "w", "2026-01-02"),
            ],
        );
        show(cx, &rig, "b");
        press_shortcut(cx, &rig, false);
        type_text(cx, &rig, "review");
        assert_eq!(highlighted_label(cx, &rig).as_deref(), Some("Review two"));
    }

    #[gpui_kit::test]
    fn hint_in_the_session_scope(cx: &mut TestAppContext) {
        let rig = rig_with(cx, Page::Start, None, Vec::new());
        press_shortcut(cx, &rig, false);
        assert_eq!(
            super::placeholder(false, Scope::Sessions),
            "Search sessions…"
        );
        assert!(selector_shown(cx, &rig, "palette-scope-hint"));
    }

    #[gpui_kit::test]
    fn hint_line_follows_the_scope(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Start,
            None,
            vec![summary("a", "Alpha", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, false);
        assert!(selector_shown(cx, &rig, "palette-scope-hint"));
        type_text(cx, &rig, ">");
        assert!(!selector_shown(cx, &rig, "palette-scope-hint"));
        keys(cx, &rig, "backspace");
        assert!(selector_shown(cx, &rig, "palette-scope-hint"));
        // The placeholder names what each scope searches.
        for (scope, text) in [
            (Scope::Sessions, "Search sessions…"),
            (Scope::Commands, "Search actions, commands and pages…"),
            (Scope::Slash, "Search slash commands…"),
        ] {
            assert_eq!(super::placeholder(false, scope), text);
        }
    }

    #[gpui_kit::test]
    fn pick_a_session_with_enter(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Sessions,
            None,
            vec![summary("a", "Alpha", "w", "2026-01-01")],
        );
        press_shortcut(cx, &rig, false);
        assert_eq!(highlighted_label(cx, &rig).as_deref(), Some("Alpha"));
        keys(cx, &rig, "enter");
        assert!(!is_open(cx, &rig));
        assert_eq!(
            main_session(cx, &rig),
            Some(SessionKey::new("test-agent", "a"))
        );
    }

    #[gpui_kit::test]
    fn tab_on_a_session_row(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            Page::Sessions,
            None,
            vec![
                summary("a", "Alpha", "w", "2026-01-02"),
                summary("b", "Beta", "w", "2026-01-01"),
            ],
        );
        press_shortcut(cx, &rig, false);
        keys(cx, &rig, "down");
        let before = highlighted_label(cx, &rig);
        assert_eq!(before.as_deref(), Some("Beta"));
        press_tab(cx, &rig);
        assert!(is_open(cx, &rig));
        assert_eq!(highlighted_label(cx, &rig), before);
        assert!(!prompt_focused(cx, &rig), "the search field keeps focus");
    }

    /// Task 3.6: one build and filter of the session scope for a
    /// three-word search over 5,000 sessions. Run with `--run-ignored only`
    /// (in a release build for the 4 ms budget).
    #[gpui_kit::test]
    #[ignore = "timing"]
    fn session_scope_with_5000_sessions(cx: &mut TestAppContext) {
        let sessions = (0..5000)
            .map(|i| {
                summary(
                    &format!("s{i}"),
                    &format!("Refactor the parser module number {i}"),
                    &format!("project{}", i % 40),
                    &format!("2026-01-{:02}", i % 28 + 1),
                )
            })
            .collect();
        let rig = rig_with(cx, Page::Sessions, None, sessions);
        press_shortcut(cx, &rig, false);
        type_text(cx, &rig, "refactor parser 4999");
        let runs = 20;
        let started = std::time::Instant::now();
        for _ in 0..runs {
            rig.app.read_with(cx, |app, cx| {
                let query = app.palette.read(cx).query(cx).to_string();
                std::hint::black_box(app.scoped_groups(&query, cx));
            });
        }
        let per_build = started.elapsed() / runs;
        println!("session scope, 5000 sessions, 3 words: {per_build:?} per build and filter");
    }

    #[gpui_kit::test]
    fn join_mesh_opens_from_any_page(cx: &mut TestAppContext) {
        let r = rig(cx, Page::Sessions, None, |_| {});
        let all = groups(cx, &r);
        assert!(entry_labels(&all, "Actions").contains(&"Join mesh\u{2026}".to_string()));
        pick(cx, &r, PaletteTarget::JoinMesh);
        let store = r.app.read_with(cx, |app, _| app.store.clone());
        assert!(store.read_with(cx, |s, _| s.join_flow().is_some()));
        // Over the current page: the page did not change.
        assert_eq!(r.app.read_with(cx, |app, _| app.page), Page::Sessions);
    }

    #[gpui_kit::test]
    fn invite_machine_is_hidden_with_mesh_off(cx: &mut TestAppContext) {
        let off = rig(cx, Page::Sessions, None, |_| {});
        assert!(
            !entry_labels(&groups(cx, &off), "Actions")
                .contains(&"Invite machine\u{2026}".to_string())
        );
        let on = rig(cx, Page::Sessions, None, |store| {
            store
                .runtime_mut_for_test("test-agent")
                .connection
                .capabilities = Some(json!({ "features": { "mesh": true } }));
        });
        assert!(
            entry_labels(&groups(cx, &on), "Actions")
                .contains(&"Invite machine\u{2026}".to_string())
        );
        pick(cx, &on, PaletteTarget::InviteMachine);
        assert!(on.app.read_with(cx, |app, _| app.invite_form));
    }
}
