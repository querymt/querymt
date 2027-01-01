//! Root view: QueryMT shell (sidebar + page) and modal overlays.

mod agents;
mod automations;
mod chrome;
mod code;
mod connectors;
mod delegates;
mod diff_view;
mod find;
mod fork;
mod inbox;
pub(crate) mod keys;
pub(crate) mod kit;
mod log_view;
mod mcp_composer;
mod mcp_servers;
mod md;
#[cfg(test)]
mod mode_follow_tests;
#[cfg(test)]
pub(crate) use md::view_style;
mod mermaid;
mod mesh;
mod mesh_invite;
mod mesh_join;
mod mesh_sharing;
pub(crate) mod model_picker;
mod nav;
mod preview;
mod profile_select;
#[cfg(test)]
pub(crate) mod scale_tests;
pub(crate) mod segment_bar;
mod selectable;
mod session_pane;
mod session_titles;
mod session_tools;
mod session_view;
mod sessions;
mod settings;
mod setup;
mod sidebar;
mod slash;
mod smooth_scroll;
mod start;
#[cfg(target_family = "wasm")]
pub(crate) use start::{BrowserImagePaste, browser_image_fits};
mod switch;
#[cfg(test)]
pub(crate) mod test_window;
mod text_menu;
mod text_settings;
mod turn_diff;
#[cfg(not(target_family = "wasm"))]
mod updates;
mod usage_data;
pub(crate) mod workspace_select;
mod workspaces;
mod worktree;

use gpui_kit::assets::IconName;

use gpui_kit::component::input::InputEvent;
use gpui_kit::component::{StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::store::launch::{LaunchError, LaunchProgress, LaunchRequest};
use crate::store::{AgentsStore, SessionSummary};
use crate::theme::{self, Palette, palette};
use settings::SettingsTab;

gpui_kit::actions!(querymt, [ToggleSidebar]);
pub use keys::bind_keys;
pub(crate) use text_settings::on_size_keys;
#[cfg(test)]
pub(crate) fn open_mcp_dialog_for_test(
    store: Entity<AgentsStore>,
    window: &mut Window,
    cx: &mut App,
) {
    mcp_servers::open_add_dialog(store, None, window, cx);
}
#[cfg(not(target_family = "wasm"))]
pub(crate) use session_pane::{SessionPane, SessionPaneEvent};
#[cfg(not(target_family = "wasm"))]
pub(crate) use session_view::{Density, RunLabels};
#[cfg(not(target_family = "wasm"))]
pub(crate) use sessions::matches_query;
#[cfg(not(target_family = "wasm"))]
pub(crate) use smooth_scroll::SmoothScroll;

/// Default and smallest width of the expanded sidebar column, without its
/// 1px hairline.
const SIDEBAR_W: f32 = 252.;
/// Width of the smallest window.
const MIN_WINDOW_W: f32 = 900.;
/// Width of the collapsed sidebar rail.
const RAIL_W: f32 = 56.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Start,
    Inbox,
    Sessions,
    Automations,
    Agents,
    Mesh,
    Settings,
    /// The open session's transcript.
    Session,
    /// First-run setup: full window, without the sidebar.
    Setup,
    /// Saved and recent workspace folders.
    Workspaces,
}

/// A session to open once its agent has listed it (a deep link, or history
/// travel to a session not open in this run).
pub(crate) struct PendingOpen {
    /// `None`: whichever agent lists it (the older `?session=` links).
    pub agent: Option<String>,
    pub session: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionTab {
    Open,
    Resolved,
    Archived,
    All,
}

/// Sessions-page refinements (desktop `SessionBrowserState`). The lifecycle
/// tabs are presets of `resolution` + `archive`; other combinations select
/// no tab.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SessionFilters {
    pub runtime: RuntimeFilter,
    pub location: LocationFilter,
    pub resolution: ResolutionFilter,
    pub archive: ArchiveFilter,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RuntimeFilter {
    Any,
    Running,
    NeedsInput,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LocationFilter {
    Any,
    Local,
    Remote,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResolutionFilter {
    Any,
    Open,
    Resolved,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFilter {
    Hide,
    Only,
    Include,
}

impl SessionTab {
    pub const ALL: [SessionTab; 4] = [
        SessionTab::Open,
        SessionTab::Resolved,
        SessionTab::Archived,
        SessionTab::All,
    ];

    /// Lifecycle filter the tab stands for.
    pub fn lifecycle(self) -> (ResolutionFilter, ArchiveFilter) {
        match self {
            SessionTab::Open => (ResolutionFilter::Open, ArchiveFilter::Hide),
            SessionTab::Resolved => (ResolutionFilter::Resolved, ArchiveFilter::Hide),
            SessionTab::Archived => (ResolutionFilter::Any, ArchiveFilter::Only),
            SessionTab::All => (ResolutionFilter::Any, ArchiveFilter::Include),
        }
    }
}

impl Default for SessionFilters {
    fn default() -> Self {
        let (resolution, archive) = SessionTab::Open.lifecycle();
        Self {
            runtime: RuntimeFilter::Any,
            location: LocationFilter::Any,
            resolution,
            archive,
        }
    }
}

impl SessionFilters {
    /// The tab matching the lifecycle filter, if any.
    pub fn tab(&self) -> Option<SessionTab> {
        SessionTab::ALL
            .into_iter()
            .find(|t| t.lifecycle() == (self.resolution, self.archive))
    }

    pub fn set_tab(&mut self, tab: SessionTab) {
        (self.resolution, self.archive) = tab.lifecycle();
    }

    /// Lifecycle state narrows the list (anything but All).
    pub fn filters_lifecycle(&self) -> bool {
        (self.resolution, self.archive) != SessionTab::All.lifecycle()
    }

    /// Refinements beyond the selected tab, for the Filters badge and the
    /// summary line (desktop `refinementLabels`).
    pub fn refinements(&self, show_location: bool) -> Vec<&'static str> {
        let mut out = Vec::new();
        match self.runtime {
            RuntimeFilter::Any => {}
            RuntimeFilter::Running => out.push("Running"),
            RuntimeFilter::NeedsInput => out.push("Needs input"),
        }
        if show_location {
            match self.location {
                LocationFilter::Any => {}
                LocationFilter::Local => out.push("Local"),
                LocationFilter::Remote => out.push("Remote"),
            }
        }
        if self.tab().is_none() {
            out.push(match self.resolution {
                ResolutionFilter::Any => "Any resolution",
                ResolutionFilter::Open => "Open",
                ResolutionFilter::Resolved => "Resolved",
            });
            out.push(match self.archive {
                ArchiveFilter::Hide => "Not archived",
                ArchiveFilter::Only => "Archived only",
                ArchiveFilter::Include => "Including archived",
            });
        }
        out
    }

    /// Clear runtime and location, and return to Open if no tab matches.
    pub fn reset_refinements(&mut self) {
        self.runtime = RuntimeFilter::Any;
        self.location = LocationFilter::Any;
        if self.tab().is_none() {
            self.set_tab(SessionTab::Open);
        }
    }
}

pub struct QmtApp {
    store: Entity<AgentsStore>,
    page: Page,
    /// Eases mouse-wheel notches into animated scrolls for every container.
    smooth_scroll: smooth_scroll::SmoothScroll,
    /// State of the Start page: the workspace and prompt fields, the options panel with its selects, the attachments and the launch in progress.
    start: start::StartUi,
    /// The model picker of the main window (design D12).
    model_picker: Entity<model_picker::ModelPicker>,
    /// State of the Sessions page: search, filters, open groups, the virtual list and the delete confirmation.
    sessions: sessions::SessionsUi,
    automations: automations::AutomationPage,
    delegates: delegates::DelegateDialog,
    setup: setup::SetupState,
    workspaces: workspaces::WorkspacesPage,
    /// State of the Agents page: the add/edit dialog and its three inputs, the open agent details and the delete confirmation.
    agents: agents::AgentsUi,
    header_drag: bool,
    /// The last header press landed on a control rather than the bare bar.
    header_press_claimed: bool,
    /// State of the Mesh page: the invite and join dialogs, the connection details, the peer sharing editor and the confirmations of a mesh switch, a revoke or a leave.
    mesh: mesh::MeshUi,
    /// State of the Settings page: the open tab, menus and disclosures, the provider key editor, the profile templates and the quick-panel shortcut recorder.
    settings: settings::SettingsUi,
    /// Appearance > Text: open family menu, its search, the size inputs.
    text: text_settings::TextUi,
    /// Workspace undo awaiting confirmation: the session asked from and the
    /// user turn to go back to.
    confirm_undo: Option<(crate::session::open::SessionKey, String)>,
    /// Fork from a reply awaiting confirmation, or being created.
    fork: Option<fork::ForkDialog>,
    /// New worktree session / worktree handoff dialog.
    worktree: Option<worktree::WorktreeDialog>,
    /// The session the main window shows.
    pane: Entity<session_pane::SessionPane>,
    /// Cards of the Inbox page.
    inbox_cards: Entity<inbox::RequestCards>,
    /// Open image lightbox (composer or chat attachments).
    preview: Option<preview::Preview>,
    preview_focus: FocusHandle,
    /// When Escape was last pressed during a running turn (double Esc cancels).
    last_escape: Option<crate::session::Instant>,
    /// The model picker was open at its last notification: its closing
    /// hands the focus back (`restore_focus`).
    model_picker_was_open: bool,
    /// Item key whose text was just copied (shows a check for a moment).
    copied: Option<String>,
    /// Where the window is and has been (back/forward, the web's URL).
    nav: nav::Nav,
    /// Focus of the app shell: keeps global shortcuts working when no
    /// control is focused.
    app_focus: FocusHandle,
    /// State of the command palette: the input and list state, whether it is open, what it lists, the row to highlight and the targets of the rows last drawn.
    palette_ui: keys::PaletteUi,
    /// Popovers just closed by an outside mouse down, so their triggers toggle.
    dismissed: kit::Dismissed,
    /// Full-size log viewer (agent logs).
    log_view: log_view::LogView,
    /// Sidebar session tabs: paging, dragging, the right-click menu.
    side: sidebar::SideUi,
    _subs: Vec<Subscription>,
}

impl QmtApp {
    /// The page shown and whether the command palette is open, for tests
    /// that check a key left the main window alone.
    #[cfg(test)]
    pub(crate) fn page_for_test(&self) -> (Page, bool) {
        (self.page, self.palette_ui.open)
    }

    pub fn new(store: Entity<AgentsStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let smooth_scroll = smooth_scroll::SmoothScroll::default();
        let mut start = start::StartUi::new(&store, &smooth_scroll, window, cx);
        let model_picker = {
            let (store, scroll) = (store.clone(), smooth_scroll.clone());
            cx.new(|cx| model_picker::ModelPicker::new(store, scroll, window, cx))
        };
        let mut sessions = sessions::SessionsUi::new(window, cx);
        let agents = agents::AgentsUi::new(initial_details(&store, cx), window, cx);
        let mesh = mesh::MeshUi::new(window, cx);
        let mut settings = settings::SettingsUi::new(window, cx);

        let mut subs = vec![
            cx.observe_in(&store, window, |this, store, window, cx| {
                // A recipe download ended: say so when the picker is not open to show it.
                let notices = store.update(cx, |s, _| s.take_recipe_notices());
                if !this.model_picker.read(cx).is_open() {
                    for notice in notices {
                        let notification = if notice.failed {
                            gpui_kit::component::notification::Notification::error(notice.text)
                        } else {
                            gpui_kit::component::notification::Notification::success(notice.text)
                        };
                        gpui_kit::component::WindowExt::push_notification(window, notification, cx);
                    }
                }
                this.open_pending_session(cx);
                // The size keys of the quick panel or a dialog.
                this.sync_size_inputs(window, cx);
                if this.page == Page::Automations {
                    this.load_automations(false, cx);
                }
                cx.notify();
            }),
            // Follow the OS light/dark switch when the theme is set to System.
            cx.observe_window_appearance(window, |this, window, cx| {
                if this.store.read(cx).prefs().dark.is_none() {
                    this.apply_theme(window, cx);
                }
            }),
            cx.subscribe_in(&start.prompt, window, |_, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&start.cwd, window, |_, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.observe_in(&model_picker, window, |this, picker, window, cx| {
                // Closing the picker (pick, Esc, Done, scrim) gives the
                // keyboard back to the page's prompt.
                let open = picker.read(cx).is_open();
                if std::mem::replace(&mut this.model_picker_was_open, open) && !open {
                    // Chosen for a delegate of the next session: back to the
                    // list of delegates, if it came from there.
                    if this.page == Page::Start && this.delegates.picking.take().is_some() {
                        this.refocus_delegates(window, cx);
                    } else {
                        this.restore_focus(window, cx);
                    }
                }
                cx.notify();
            }),
            cx.subscribe(
                &model_picker,
                |this, _, ev: &model_picker::ModelPickerEvent, cx| match ev {
                    model_picker::ModelPickerEvent::Picked { key } => this.on_model_picked(key, cx),
                },
            ),
            cx.subscribe_in(&sessions.query, window, |_, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        for input in [&agents.name, &agents.command, &agents.address] {
            subs.push(
                cx.subscribe_in(input, window, |this, _, ev: &InputEvent, _, cx| match ev {
                    InputEvent::PressEnter { .. } => this.save_dialog(cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                }),
            );
        }

        let app_focus = cx.focus_handle();
        app_focus.focus(window, cx);
        // Removing a focused control (closing a popover, the palette, …)
        // returns focus to the shell so shortcuts keep working.
        subs.push(cx.on_focus_lost(window, |this, window, cx| this.app_focus.focus(window, cx)));
        let palette_ui = keys::PaletteUi::new(window, cx);
        subs.push(cx.subscribe_in(
            &start.select.query,
            window,
            |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => this.pick_option_at_cursor(window, cx),
                InputEvent::Change => {
                    this.start.select.reset_cursor();
                    cx.notify();
                }
                _ => {}
            },
        ));

        let first = nav::initial_route(cx);
        let page = first.as_ref().map_or(Page::Start, |r| match r {
            // Shown once its agent lists it.
            nav::Route::Session { .. } => Page::Start,
            r => r.page(),
        });
        let mut pending_open = None;
        match &first {
            Some(nav::Route::Sessions(tab)) => sessions.filters.set_tab(*tab),
            Some(nav::Route::Settings(tab)) => settings.tab = *tab,
            Some(nav::Route::Session { agent, session }) => {
                pending_open = Some(PendingOpen {
                    agent: (!agent.is_empty()).then(|| nav::agent_of_url(store.read(cx), agent)),
                    session: session.clone(),
                })
            }
            _ => {}
        }
        // A session link without its agent records the session once open.
        let first = match first {
            Some(nav::Route::Session { agent, .. }) if agent.is_empty() => nav::Route::Start,
            Some(route) => route,
            None => nav::Route::Start,
        };
        subs.push(
            cx.subscribe(&store, |this, _, ev: &crate::store::StoreEvent, _| {
                if let crate::store::StoreEvent::Deleted(key) = ev {
                    this.forget_session(key);
                }
            }),
        );
        #[cfg(target_family = "wasm")]
        nav::listen(window, cx);
        let workspaces =
            workspaces::WorkspacesPage::new(store.clone(), smooth_scroll.clone(), window, cx);
        subs.push(workspaces.subscribe(window, cx));
        let (log_view, log_sub) = log_view::LogView::new(window, cx);
        subs.push(log_sub);
        subs.extend(mesh.sharing.subscribe(window, cx));
        subs.push(mesh_join::subscribe(&mesh.join_input, window, cx));
        let pane = {
            let (store, scroll) = (store.clone(), smooth_scroll.clone());
            cx.new(|cx| session_pane::SessionPane::new(store, scroll, window, cx))
        };
        subs.push(cx.subscribe_in(&pane, window, Self::on_pane_event));
        subs.push(cx.observe(&pane, |_, _, cx| cx.notify()));
        let inbox_cards = {
            let store = store.clone();
            cx.new(|cx| inbox::RequestCards::new(store, cx))
        };
        subs.push(cx.subscribe_in(&inbox_cards, window, Self::on_cards_event));
        subs.push(cx.observe(&inbox_cards, |_, _, cx| cx.notify()));
        let opening = pending_open.is_some();
        start.pending_open = pending_open;
        let mut this = Self {
            store,
            page,
            smooth_scroll,
            model_picker,
            start,
            automations: Default::default(),
            delegates: Default::default(),
            setup: Default::default(),
            workspaces,
            sessions,
            agents,
            header_drag: false,
            header_press_claimed: false,
            mesh,
            settings,
            text: text_settings::TextUi::new(window, cx),
            confirm_undo: None,
            fork: None,
            worktree: None,
            pane,
            inbox_cards,
            preview: None,
            preview_focus: cx.focus_handle(),
            last_escape: None,
            model_picker_was_open: false,
            copied: None,
            // A session to open keeps its URL until it does.
            nav: nav::Nav::new(first, opening),
            app_focus,
            palette_ui,
            dismissed: kit::Dismissed::default(),
            log_view,
            side: Default::default(),
            _subs: subs,
        };
        this.watch_first_run(cx);
        #[cfg(test)]
        if let Some(session) = this.store.update(cx, |s, _| s.take_test_main()) {
            this.pane.update(cx, |pane, cx| pane.show(session, cx));
        }
        this
    }

    /// Open the deep-linked session (the URL, `QMT_SESSION`, history
    /// travel) once the store knows about it. Driven by store
    /// notifications, not by `render`.
    fn open_pending_session(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.start.pending_open.as_ref() else {
            return;
        };
        let store = self.store.read(cx);
        let found = match &pending.agent {
            Some(agent) => store.session_summary(agent, &pending.session),
            None => store
                .all_sessions()
                .into_iter()
                .find(|s| s.id == pending.session),
        }
        .cloned();
        if let Some(summary) = found {
            self.start.pending_open = None;
            self.open_summary(&summary, cx);
        }
    }

    /// The session page with its composer focused, as a window opens on a
    /// session (the film spike).
    #[cfg(test)]
    pub(crate) fn show_session_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.go(Page::Session, cx);
        self.pane
            .update(cx, |pane, cx| pane.focus_composer(window, cx));
    }

    /// `page` as the sidebar opens it (the film harness).
    #[cfg(test)]
    pub(crate) fn show_page_for_test(&mut self, page: Page, cx: &mut Context<Self>) {
        self.go(page, cx);
    }

    fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        // Going somewhere gives up on a session still to be opened.
        self.abandon_pending_open();
        self.page = page;
        self.pane.update(cx, |pane, _| pane.close_panels());
        if page == Page::Automations {
            self.load_automations(true, cx);
        }
        // Mesh and Settings show live server data: refresh it on entry.
        if matches!(page, Page::Mesh | Page::Settings)
            && let Some(agent) = self.store.read(cx).primary_agent()
        {
            self.store.update(cx, |s, cx| {
                s.refresh_extras(&agent, cx);
                // Provider usage in Settings > Providers; kept a minute.
                if page == Page::Settings && self.settings.tab == SettingsTab::Providers {
                    s.load_accounts(&agent, false, cx);
                }
            });
        }
        cx.notify();
    }

    /// Hand focus back after a popover, picker or palette closes: to the
    /// prompt of the page when it has one on screen (Start, or a session
    /// that is not read-only), else to the app shell so shortcuts keep working.
    pub(super) fn restore_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.page {
            Page::Start => self.start.prompt.update(cx, |s, cx| s.focus(window, cx)),
            Page::Session if self.main_view(cx).is_some_and(|v| v.access.is_none()) => self
                .pane
                .update(cx, |pane, cx| pane.focus_composer(window, cx)),
            _ => self.app_focus.focus(window, cx),
        }
    }

    /// Whether a composer popover or picker is open: what Escape hands the
    /// focus back from (dialogs with fields of their own are not).
    fn composer_popover_open(&self, cx: &App) -> bool {
        !self.delegates.open
            && (self.palette_ui.open
                || self.model_picker.read(cx).is_open()
                || self.pane.read(cx).composer.options_open
                || self.start.has_overlay())
    }

    /// Re-apply theme mode + accent from preferences.
    pub(crate) fn apply_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let system_dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        self.apply_theme_for(system_dark, cx);
        // A theme may bring its own size: the size inputs show what is in force.
        self.sync_size_inputs(window, cx);
    }

    /// [`Self::apply_theme`] with the desktop's appearance given: System mode
    /// shows the chosen dark or light theme of it.
    fn apply_theme_for(&mut self, system_dark: bool, cx: &mut Context<Self>) {
        // Copy out what is needed: this runs on every picker click.
        let prefs = &self.store.read(cx).prefs();
        let dark = prefs.dark.unwrap_or(system_dark);
        let appearance = prefs.appearance(dark);
        let fonts = prefs.fonts();
        theme::apply_with(appearance, &fonts, cx);
        cx.notify();
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.side.resize = None;
        self.store.update(cx, |s, cx| {
            s.update_prefs(|p| p.sidebar_collapsed = !p.sidebar_collapsed, cx)
        });
    }

    /// Close the top-most overlay. Returns whether one was open.
    fn close_topmost(&mut self, cx: &mut Context<Self>) -> bool {
        if self.preview.take().is_some() || self.close_palette(cx) {
            return true;
        }
        if self.side.menu.take().is_some()
            || self.settings.close_menus()
            || self.text.menu.take().is_some()
        {
            return true;
        }
        if self.close_log_view() {
            return true;
        }
        let model_closed = self.model_picker.update(cx, |picker, cx| picker.close(cx));
        if std::mem::take(&mut self.start.options_open) || model_closed {
            return true;
        }
        if self.pane.update(cx, |pane, _| pane.close_popover()) {
            return true;
        }
        if self.settings.close_confirmation()
            || self.confirm_undo.take().is_some()
            || self.close_fork_dialog()
            || self.close_worktree_dialog()
            || self.agents.confirm_delete.take().is_some()
            || self.sessions.close_overlays()
            || self.agents.dialog.take().is_some()
            || self.close_join_dialog(cx)
            || self.close_invite_dialog(cx)
            || self.mesh.close_confirm()
            || self.agents.details.take().is_some()
            || self.close_workspace_overlay()
            || (self.page == Page::Mesh && self.mesh.sharing.close_editor())
        {
            return true;
        }
        // Below every popover and dialog: Escape closes those first.
        self.page == Page::Session && self.pane.update(cx, |pane, _| pane.close_turn_diff())
    }

    fn start_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = self.start.prompt.read(cx).value().trim().to_string();
        let cwd = self.start.cwd.read(cx).value().trim().to_string();
        let Some(agent) = self.store.read(cx).primary_agent() else {
            return;
        };
        if (prompt.is_empty() && self.start.attachments.is_empty()) || self.start.launch.busy {
            return;
        }
        // The composer says why.
        if self.store.read(cx).launch_target_denied(&agent).is_some() {
            return;
        }
        if cwd.is_empty() {
            self.start.launch.error =
                Some("Choose a workspace: an absolute path on the agent's machine.".into());
            cx.notify();
            return;
        }
        #[cfg(any(target_family = "wasm", test))]
        {
            self.start.browser_paste_epoch += 1;
        }
        let attachments = std::mem::take(&mut self.start.attachments);
        self.start.attach_error = None;
        let placement = self.store.read(cx).placement();
        self.start.launch = LaunchProgress {
            busy: true,
            creating_on: self.store.read(cx).creating_on(&agent, &placement),
            ..Default::default()
        };
        let mcp = self.store.read(cx).launch_mcp(&agent);
        let delegates = self.store.read(cx).launch_routes(&agent);
        // A choice made from now on is for the session after this one.
        let choices = self.store.update(cx, |s, _| s.take_launch_choices());
        let request = LaunchRequest {
            agent_id: agent,
            cwd,
            prompt,
            attachments,
            placement,
            model: None,
            reasoning: None,
            mode: None,
            mcp,
            delegates,
            prepared: self.start.refused.take().and_then(|r| r.prepared),
        };
        // The start page shows the new session in this window: the
        // placeholder takes the place of the one it showed.
        self.pane.update(cx, |pane, cx| pane.clear(cx));
        let (text, files) = (request.prompt.clone(), request.attachments.clone());
        let launched = self.store.update(cx, |s, cx| s.launch(request, cx));
        self.start.launch_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = launched.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if result.is_err() {
                    app.return_to_start(text, files, window, cx);
                    app.store
                        .update(cx, |s, _| s.give_back_launch_choices(choices));
                }
                app.finish_launch(result, window, cx)
            });
        }));
        self.page = Page::Session;
        self.start
            .prompt
            .update(cx, |s, cx| s.set_value(SharedString::default(), window, cx));
    }

    /// No session took the start page's prompt: it is there again, before
    /// what was typed since.
    fn return_to_start(
        &mut self,
        text: String,
        files: Vec<crate::store::Attachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut draft = crate::store::drafts::Draft {
            text: self.start.prompt.read(cx).value().to_string(),
            attachments: std::mem::take(&mut self.start.attachments),
            edit: 0,
        };
        draft.put_back(text, files);
        self.start.attachments = draft.attachments;
        self.start.prompt.update(cx, |s, cx| {
            s.set_value(SharedString::from(draft.text), window, cx)
        });
    }

    /// The launch of this window ended: show its session, or its error.
    fn finish_launch(
        &mut self,
        result: Result<Entity<crate::session::open::OpenSession>, LaunchError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start.launch.busy = false;
        self.start.launch.creating_on = None;
        match result {
            Ok(session) => {
                self.store.update(cx, |s, _| s.forget_launch_picks());
                self.start.launch.last_started = Some(session.read(cx).key.session.to_string());
                self.pane.update(cx, |pane, cx| {
                    pane.back.clear();
                    pane.show(session, cx)
                });
            }
            // What helps is on the New Session page: its text and choices.
            Err(LaunchError::Refused(refused)) => {
                self.start.refused = Some(*refused);
                if self.page == Page::Session && self.pane.read(cx).session().is_none() {
                    self.page = Page::Start;
                    self.restore_focus(window, cx);
                }
                if self.page == Page::Start {
                    // Why is said above the composer.
                    self.text.page.scroll.set_offset(Point::default());
                }
            }
            Err(err) => self.start.launch.error = Some(err.to_string()),
        }
        cx.notify();
    }

    // ---- shell ---------------------------------------------------------------

    fn nav_item(
        &self,
        page: Page,
        icon: IconName,
        label: &'static str,
        trailing: Option<AnyElement>,
        p: &Palette,
        cx: &Context<Self>,
    ) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
        let active = self.page == page;
        let store = self.store.read(cx);
        // Agents in trouble (desktop `agentsNeedingAttention`): a dot that
        // says which and why.
        let trouble: Option<SharedString> = (page == Page::Agents)
            .then(|| store.agents_needing_attention())
            .filter(|list| !list.is_empty())
            .map(|list| {
                list.into_iter()
                    .map(|(name, why)| format!("{name} {why}"))
                    .collect::<Vec<_>>()
                    .join("\n")
                    .into()
            });
        let trouble_dot = |t: SharedString| {
            div()
                .id("agents-attention")
                .debug_selector(|| "agents-attention".into())
                .flex_none()
                .size(kit::rpx(7.))
                .rounded_full()
                .bg(p.warn)
                .tooltip(move |window, cx| kit::wrap_tip(t.clone()).build(window, cx))
        };
        if self.side.folded {
            let badge = match page {
                Page::Inbox => Some((store.pending_request_count(), p.accent)),
                Page::Agents => Some((store.connected_ids().len(), p.success)),
                _ => None,
            }
            .filter(|(count, _)| *count > 0)
            .map(|(count, color)| {
                div()
                    .absolute()
                    .top(kit::rpx(-3.))
                    .right(kit::rpx(-3.))
                    .min_w(kit::rpx(18.))
                    .h(kit::rpx(18.))
                    .px(kit::rpx(3.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border(kit::rpx(2.))
                    .border_color(p.bg)
                    .bg(color)
                    .text_size(kit::rpx(10.))
                    .font_semibold()
                    .text_color(p.on_accent)
                    .child(if count > 99 {
                        "99+".to_string()
                    } else {
                        count.to_string()
                    })
            });
            let tip: SharedString = match &trouble {
                Some(t) => format!("{label}\n{t}").into(),
                None => label.into(),
            };
            return kit::rail_button(label, active, p)
                .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
                .child(kit::icon(
                    icon,
                    18.,
                    if active { p.accent } else { p.muted },
                ))
                .children(badge)
                .when_some(trouble, |el, t| {
                    el.child(
                        div()
                            .absolute()
                            .bottom(kit::rpx(1.))
                            .right(kit::rpx(1.))
                            .p(kit::rpx(1.5))
                            .rounded_full()
                            .bg(p.bg)
                            .child(trouble_dot(t)),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| this.go(page, cx)))
                .test_support();
        }
        // Flat list row on the shell background: selection is an accent tint
        // (same as `list_active`), hover is the quieter neutral fill.
        let hover_bg = p.card_hover;
        h_flex()
            .id(label)
            .gap_2p5()
            .px_2()
            .h(kit::rpx(32.))
            .rounded(kit::rpx(8.))
            .cursor_pointer()
            .text_sm()
            .text_color(if active { p.text } else { p.muted })
            .when(active, |el| el.bg(p.accent_dim).font_medium())
            .when(!active, |el| el.hover(move |el| el.bg(hover_bg)))
            .child(kit::icon(
                icon,
                16.,
                if active { p.accent } else { p.muted },
            ))
            .child(div().flex_1().child(label))
            .children(trouble.map(trouble_dot))
            .children(trailing)
            .on_click(cx.listener(move |this, _, _, cx| this.go(page, cx)))
            // Every entry is found by its label (its id), which the driver
            // and the film harness click; inert without `test-support`.
            .test_support()
    }

    fn collapse_button(&self, collapsed: bool, cx: &mut Context<Self>) -> AnyElement {
        if collapsed {
            let p = palette(cx);
            return kit::rail_button("sidebar-toggle", false, p)
                .tooltip(|window, cx| kit::wrap_tip("Expand sidebar (Ctrl+B)").build(window, cx))
                .child(kit::icon(IconName::PanelLeftOpen, 18., p.muted))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)))
                .into_any_element();
        }
        kit::icon_button(
            "sidebar-toggle",
            IconName::PanelLeftClose,
            "Collapse sidebar (Ctrl+B)",
        )
        .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)))
        .into_any_element()
    }

    fn render_sidebar_rail(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = *palette(cx);
        // "Update available", when a newer version was found (native only).
        #[cfg(not(target_family = "wasm"))]
        let update_item = self.update_nav(true, &p, cx);
        #[cfg(target_family = "wasm")]
        let update_item: Option<AnyElement> = None;
        // Pinned then open, in their tab order (see `sidebar_shown`).
        let tiles = self.side_list(true, window, cx);
        let separator = || {
            div()
                .flex_none()
                .w(kit::rpx(28.))
                .py_0p5()
                .child(kit::divider(&p))
        };
        // Flat, transparent rail like the desktop app's collapsed sidebar: no
        // card, no borders; tiles are ghost buttons that only fill on hover.
        div()
            .flex_none()
            .w(kit::rpx(RAIL_W))
            .h_full()
            .pl_2()
            .pb_2()
            .child(
                v_flex()
                    .id("rail")
                    .size_full()
                    // Its items keep their size: a short window scrolls them.
                    .overflow_y_scroll()
                    .items_center()
                    .pt_1()
                    .gap_1p5()
                    .child(self.nav_item(
                        Page::Start,
                        IconName::LayoutDashboard,
                        "Start",
                        None,
                        &p,
                        cx,
                    ))
                    .child(self.nav_item(
                        Page::Inbox,
                        IconName::Inbox,
                        "Inbox",
                        inbox_badge(self.store.read(cx).pending_request_count(), &p),
                        &p,
                        cx,
                    ))
                    .child(self.nav_item(
                        Page::Sessions,
                        IconName::MessagesSquare,
                        "Sessions",
                        None,
                        &p,
                        cx,
                    ))
                    .child(self.nav_item(
                        Page::Workspaces,
                        IconName::FolderOpen,
                        "Workspaces",
                        None,
                        &p,
                        cx,
                    ))
                    .child(separator())
                    .child(self.nav_item(Page::Agents, IconName::Bot, "Agents", None, &p, cx))
                    .child(self.nav_item(Page::Mesh, IconName::Network, "Mesh", None, &p, cx))
                    .child(self.nav_item(
                        Page::Automations,
                        IconName::CalendarClock,
                        "Automations",
                        None,
                        &p,
                        cx,
                    ))
                    .child(separator())
                    .child(
                        div()
                            .flex_1()
                            .min_h(kit::rpx(kit::RAIL_TILE))
                            .w_full()
                            .flex()
                            .child(tiles),
                    )
                    .child(separator())
                    .children(update_item)
                    .child(self.nav_item(
                        Page::Settings,
                        IconName::Settings,
                        "Settings",
                        None,
                        &p,
                        cx,
                    ))
                    // Folded for want of room, it cannot be expanded.
                    .when(self.store.read(cx).prefs().sidebar_collapsed, |el| {
                        el.child(self.collapse_button(true, cx))
                    }),
            )
            .into_any_element()
    }

    /// Width the sidebar (or the collapsed rail) takes from the window's left
    /// edge, including the hairline after the full sidebar.
    pub(super) fn sidebar_width(&self, cx: &App) -> Pixels {
        if self.side.folded {
            kit::ui_px(cx, RAIL_W)
        } else {
            kit::ui_px(cx, self.side.width) + px(1.)
        }
    }

    fn render_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // The right-click menu floats over everything; it lives here so it
        // shows on every page.
        let menu = self.render_side_menu(window, cx);
        let bar = if self.side.folded {
            self.render_sidebar_rail(window, cx)
        } else {
            self.render_sidebar_full(window, cx)
        };
        h_flex()
            .flex_none()
            .h_full()
            .child(bar)
            .children(menu)
            .into_any_element()
    }

    fn render_sidebar_full(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = *palette(cx);
        // "Update available", when a newer version was found (native only).
        #[cfg(not(target_family = "wasm"))]
        let update_item = self.update_nav(false, &p, cx);
        #[cfg(target_family = "wasm")]
        let update_item: Option<AnyElement> = None;
        // Pinned then open, in tab order, virtualized (see `side_list`).
        let sessions_list = self.side_list(false, window, cx);
        let (pinned_in_list, open_total) = self.side_header_info();
        let catalog_loading = self.catalog_loading(cx);
        let store = self.store.read(cx);
        let connected = store.connected_ids();
        let total = store.configs().len();
        let peers = connected
            .iter()
            .filter_map(|id| store.runtime(id)?.mesh_state.mesh.as_ref().map(|m| m.peers))
            .max();

        let section = |text: &'static str| sidebar::section(text, &p);
        let hairline = || div().mx_2().child(kit::divider(&p));
        let agents_count = h_flex()
            .text_xs()
            .child(
                div()
                    .font_semibold()
                    .text_color(if connected.is_empty() {
                        p.dim
                    } else {
                        p.success
                    })
                    .child(connected.len().to_string()),
            )
            .child(div().text_color(p.dim).child(format!(" / {total}")))
            .into_any_element();
        // Without pinned sessions the header stays put above the list.
        let open_header =
            (!pinned_in_list).then(|| self.open_header(catalog_loading, open_total, &p, cx));

        // No card: the sidebar is a column of the window chrome, on the same
        // `p.bg` plane as the title bar and the collapsed rail. The 9px gutter
        // puts the 16px nav icons on the title bar's brand-mark axis, and the
        // only edge is one hairline on the right, inset from top and bottom.
        h_flex()
            .flex_none()
            .h_full()
            .items_stretch()
            .child(
                v_flex()
                    .id("sidebar")
                    .w(kit::rpx(self.side.width))
                    .h_full()
                    // As the rail.
                    .overflow_y_scroll()
                    .pl(kit::rpx(9.))
                    .pr_2()
                    .pb_2()
                    .gap_0p5()
                    .child(section("Work"))
                    .child(self.nav_item(
                        Page::Start,
                        IconName::LayoutDashboard,
                        "Start",
                        None,
                        &p,
                        cx,
                    ))
                    .child(self.nav_item(
                        Page::Inbox,
                        IconName::Inbox,
                        "Inbox",
                        inbox_badge(self.store.read(cx).pending_request_count(), &p),
                        &p,
                        cx,
                    ))
                    .child(self.nav_item(
                        Page::Sessions,
                        IconName::MessagesSquare,
                        "Sessions",
                        None,
                        &p,
                        cx,
                    ))
                    .child(self.nav_item(
                        Page::Workspaces,
                        IconName::FolderOpen,
                        "Workspaces",
                        None,
                        &p,
                        cx,
                    ))
                    .child(section("Manage"))
                    .child(self.nav_item(
                        Page::Agents,
                        IconName::Bot,
                        "Agents",
                        Some(agents_count),
                        &p,
                        cx,
                    ))
                    .child(self.nav_item(
                        Page::Mesh,
                        IconName::Network,
                        "Mesh",
                        peers.map(|n| {
                            div()
                                .text_xs()
                                .text_color(p.dim)
                                .child(n.to_string())
                                .into_any_element()
                        }),
                        &p,
                        cx,
                    ))
                    .child(self.nav_item(
                        Page::Automations,
                        IconName::CalendarClock,
                        "Automations",
                        None,
                        &p,
                        cx,
                    ))
                    .child(div().pt_3().child(hairline()))
                    .children(open_header)
                    .child(v_flex().flex_1().min_h(kit::rpx(60.)).child(sessions_list))
                    .child(div().pt_1().pb_1().child(hairline()))
                    .children(update_item)
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                self.nav_item(
                                    Page::Settings,
                                    IconName::Settings,
                                    "Settings",
                                    None,
                                    &p,
                                    cx,
                                )
                                .flex_1(),
                            )
                            .child(self.collapse_button(false, cx)),
                    ),
            )
            .child(self.sidebar_separator(&p, cx))
            .into_any_element()
    }
}

/// Open the main window on `store` and return it with its root view.
///
/// Opening is a task (gpui-kit 1.0): every caller awaits it before using the
/// window; see `open_at_startup` in `main.rs`.
pub fn open_main_window(
    store: &Entity<AgentsStore>,
    cx: &mut App,
) -> Task<Result<(AnyWindowHandle, Entity<QmtApp>)>> {
    let options = if cfg!(target_family = "wasm") {
        WindowOptions::default()
    } else {
        let bounds = Bounds::centered(None, size(px(1320.), px(860.)), cx);
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(MIN_WINDOW_W), px(560.))),
            // Keep our custom header; the upstream Linux frame needs a
            // transparent surface around it for its rounded corners and shadow.
            titlebar: Some(TitlebarOptions {
                title: Some("QueryMT".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(14.), px(15.))),
            }),
            app_owns_titlebar_drag: true,
            window_decorations: Some(WindowDecorations::Client),
            window_background: if cfg!(target_os = "linux") {
                WindowBackgroundAppearance::Transparent
            } else {
                WindowBackgroundAppearance::Opaque
            },
            app_id: Some("querymt-gpui".into()),
            ..Default::default()
        }
    };
    let store = store.clone();
    gpui_kit::open_window(options, cx, |window, cx| {
        cx.new(|cx| QmtApp::new(store, window, cx))
    })
}

fn inbox_badge(n: usize, p: &Palette) -> Option<AnyElement> {
    (n > 0).then(|| kit::tone_chip(n.to_string(), p.accent).into_any_element())
}

/// The first agent's details dialog open from the start (`?details=1` on
/// the web, `QMT_DETAILS` natively). Handy for testing. The first page is
/// [`nav::initial_route`]'s.
fn initial_details(store: &Entity<AgentsStore>, cx: &App) -> Option<String> {
    #[cfg(target_family = "wasm")]
    let details = web_sys::window()
        .and_then(|w| w.location().search().ok())
        .unwrap_or_default()
        .trim_start_matches('?')
        .split('&')
        .any(|kv| kv.starts_with("details="));
    #[cfg(not(target_family = "wasm"))]
    let details = std::env::var("QMT_DETAILS").is_ok();
    details
        .then(|| store.read(cx).configs().first().map(|c| c.id.clone()))
        .flatten()
}

/// Renders of the main window per second, and the time they took, logged
/// once a second while it renders more than [`BUSY_RENDERS`] times a second.
/// "Slow app render" only sees one long render; a short one repeated many
/// times a second (a ticking clock re-rendering the window) burns as much.
fn note_render_rate(now_ms: f64, render_ms: f64) {
    /// Renders a second above which the rate is logged.
    const BUSY_RENDERS: u32 = 20;
    thread_local! {
        /// Start of the current second, renders in it and their total time.
        static RATE: std::cell::Cell<(f64, u32, f64)> = const { std::cell::Cell::new((0., 0, 0.)) };
    }
    RATE.with(|rate| {
        let (start, renders, total) = rate.get();
        let elapsed = now_ms - start;
        if elapsed < 1000. {
            rate.set((start, renders + 1, total + render_ms));
            return;
        }
        // The window lasts as long as the app idled: compare the rate, not
        // the count.
        let per_second = f64::from(renders) * 1000. / elapsed;
        if per_second > f64::from(BUSY_RENDERS) {
            tracing::debug!(
                render.per_second = per_second,
                render.total_ms = total,
                "busy app renders"
            );
        }
        rate.set((now_ms, 1, render_ms));
    });
}

impl Render for QmtApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = *palette(cx);
        let render_started = crate::util::now_ms();
        // Sessions that came and went since the last frame take or leave
        // their place in the sidebar.
        self.store.update(cx, |s, _| s.sync_sidebar_order());
        // Whatever moved the window since the last frame is a history step.
        self.sync_route(cx);
        self.aim_model_picker(cx);
        if self.side.drop_target.is_some() && !cx.has_active_drag() {
            self.side.drop_target = None;
        }
        self.sync_sidebar_width(window, cx);
        self.text.page.keep(window.rem_size());
        let body = match self.page {
            Page::Start => self.render_start(cx).into_any_element(),
            Page::Sessions => self.render_sessions(cx).into_any_element(),
            Page::Agents => self.render_agents(cx).into_any_element(),
            Page::Mesh => self.render_mesh(window, cx).into_any_element(),
            Page::Automations => self.render_automations(cx).into_any_element(),
            Page::Settings => self.render_settings(cx).into_any_element(),
            Page::Inbox => self.render_inbox(window, cx).into_any_element(),
            Page::Session => self.render_session_page(cx),
            Page::Setup => self.render_setup(cx).into_any_element(),
            Page::Workspaces => self.render_workspaces(cx).into_any_element(),
        };
        let setup = self.page == Page::Setup;
        let radii = gpui_kit::component::window_corner_radii(window, cx);
        // Full-window scrims must round themselves: GPUI's overflow mask is
        // rectangular, so the frame's `overflow_hidden` can't clip their corners.
        let overlay = self
            .render_preview(radii, window, cx)
            .or_else(|| self.render_palette(radii, window, cx))
            .or_else(|| self.render_log_view(radii, window, cx))
            .or_else(|| {
                matches!(self.page, Page::Session | Page::Start)
                    .then(|| self.render_delegate_dialog(radii, cx))
                    .flatten()
            })
            .or_else(|| {
                (self.page == Page::Session)
                    .then(|| self.render_fork_dialog(radii, cx))
                    .flatten()
            })
            .or_else(|| {
                (self.page == Page::Session)
                    .then(|| self.render_worktree_dialog(radii, window, cx))
                    .flatten()
            })
            .or_else(|| {
                self.model_picker
                    .update(cx, |picker, cx| picker.render_modal(radii, cx))
            })
            .or_else(|| {
                (self.page == Page::Mesh)
                    .then(|| self.render_share_models_modal(radii, cx))
                    .flatten()
            })
            .or_else(|| self.render_automation_overlay(radii, cx))
            .or_else(|| self.render_workspace_overlay(radii, cx))
            .or_else(|| self.render_mesh_action(radii, cx))
            .or_else(|| self.render_join_dialog(radii, window, cx))
            .or_else(|| self.render_invite_dialog(radii, cx))
            .or_else(|| self.render_overlay(radii, cx));
        let machine = (self.page == Page::Mesh)
            .then(|| self.render_machine_modal(radii, window, cx))
            .flatten();
        let header = self.render_header(window, cx).into_any_element();
        let render_ms = crate::util::now_ms() - render_started;
        if render_ms > 16. {
            tracing::warn!(render.ms = render_ms, "slow app render");
        }
        note_render_rate(render_started, render_ms);

        let root = v_flex()
            .track_focus(&self.app_focus)
            .when(self.side.resize.is_some(), |el| el.cursor_col_resize())
            .relative()
            .size_full()
            .rounded_tl(radii.top_left)
            .rounded_tr(radii.top_right)
            .rounded_bl(radii.bottom_left)
            .rounded_br(radii.bottom_right)
            .bg(p.bg)
            .text_color(p.text)
            .font_family(kit::sans_family(cx));
        self.on_shortcuts(root, cx)
            // First child: its capture listener must precede every scroll container's.
            .child({
                let prefs = &self.store.read(cx).prefs();
                let or = |v: &str, default: &'static str| {
                    if v.is_empty() {
                        default.to_string()
                    } else {
                        v.to_string()
                    }
                };
                let preset = or(&prefs.scroll_smoothing, smooth_scroll::DEFAULT_PRESET);
                let curve = or(&prefs.scroll_curve, smooth_scroll::DEFAULT_CURVE);
                let inertia = or(&prefs.scroll_inertia, smooth_scroll::DEFAULT_INERTIA);
                self.smooth_scroll.set_preset(&preset, &curve, &inertia);
                self.smooth_scroll.element()
            })
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key != "escape" {
                    return;
                }
                // The composer's command list is the innermost thing: its Esc
                // closes only it, and does not count toward the double Esc.
                if this.page == Page::Session
                    && this
                        .pane
                        .update(cx, |pane, cx| pane.close_slash_list(window, cx))
                {
                    this.last_escape = None;
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                let popover = this.composer_popover_open(cx);
                if this.close_delegate_dialog(window, cx)
                    || this.close_topmost(cx)
                    || this.close_automation_overlay(cx)
                {
                    // A picker that only went back a step keeps the keyboard.
                    if popover && !this.composer_popover_open(cx) {
                        this.restore_focus(window, cx);
                    }
                    this.last_escape = None;
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                // Desktop: a second Escape within 700ms stops the running turn.
                let running =
                    this.page == Page::Session && this.main_view(cx).is_some_and(|v| v.running());
                if !running {
                    this.last_escape = None;
                    return;
                }
                let now = crate::session::Instant::now();
                if this
                    .last_escape
                    .is_some_and(|t| now.duration_since(t) <= std::time::Duration::from_millis(700))
                {
                    this.last_escape = None;
                    this.pane.update(cx, |pane, cx| pane.cancel(cx));
                    cx.stop_propagation();
                } else {
                    this.last_escape = Some(now);
                }
            }))
            .child(header)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    // Setup is left only by finishing or skipping it.
                    .when(!setup, |el| {
                        let sidebar = self.render_sidebar(window, cx);
                        el.child(self.smooth_scroll.region("sidebar", sidebar))
                    })
                    .child(self.smooth_scroll.region(
                        "page",
                        // These pages scroll their own (virtualized) lists.
                        if matches!(self.page, Page::Session | Page::Sessions) {
                            div().id("page").flex_1().min_w_0().h_full().child(body)
                        } else {
                            div()
                                .id("page")
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .overflow_y_scroll()
                                .track_scroll(&self.text.page.scroll)
                                .child(body)
                        },
                    )),
            )
            .children(machine)
            .children(overlay.map(|el| self.smooth_scroll.region("overlay", el)))
            .into_any_element()
    }
}
