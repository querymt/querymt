//! Navigation of the main window: where it is ([`Route`]), its back/forward
//! history, and on the web the browser's address bar and history.
//!
//! The app's state stays what it was (the page, the Sessions tab, the
//! Settings section, the session in the pane); every frame
//! [`QmtApp::sync_route`] reads the route back from it and records it when
//! it changed. So every way of getting somewhere (sidebar, palette, links,
//! shortcuts, a delegate opening its child) lands in the history without
//! each of them knowing about it.
//!
//! Desktop: Alt+Left / Alt+Right (Cmd+[ / Cmd+] on macOS), the mouse's back
//! and forward buttons, and Backspace / Shift+Backspace outside text fields
//! walk the history; F5 (and Ctrl/Cmd+R) refreshes what the page shows.
//!
//! Web: the route is the URL (the old web UI's paths, so its links keep
//! working), each change is a browser history entry, and the browser's own
//! back, forward and reload work. Backspace (which browsers no longer use
//! for back) and the mouse's back and forward buttons (which the canvas
//! keeps from the browser) walk the browser's history too.

use std::collections::{HashMap, HashSet};

use gpui_kit::*;

use super::settings::SettingsTab;
use super::{Page, QmtApp, SessionTab};
use crate::session::open::{SessionKey, SessionRef};

/// Entries kept; older ones fall off the back.
const HISTORY_LIMIT: usize = 100;

/// How a session URL names the agent of the server serving the page (the
/// old web UI's name): its own id (`ws-<host:port>`) depends on the address
/// the page was opened at.
const EMBEDDED_AGENT: &str = "qmtcode-embedded";

/// The agent id as a session URL names it.
pub(crate) fn url_agent(store: &crate::store::AgentsStore, id: &str) -> String {
    if store.configs().iter().any(|c| c.id == id && c.host_managed) {
        EMBEDDED_AGENT.into()
    } else {
        id.into()
    }
}

/// The agent id a session URL's agent stands for.
pub(crate) fn agent_of_url(store: &crate::store::AgentsStore, agent: &str) -> String {
    if agent == EMBEDDED_AGENT
        && let Some(c) = store.configs().iter().find(|c| c.host_managed)
    {
        return c.id.clone();
    }
    agent.into()
}

/// Where the main window is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    Start,
    Inbox,
    /// A named tab. Filters that match no tab have no route of their own:
    /// a URL could not bring them back.
    Sessions(SessionTab),
    Workspaces,
    Agents,
    Mesh,
    Automations,
    Settings(SettingsTab),
    Session {
        agent: String,
        session: String,
    },
}

const SIMPLE: [(Route, &str); 6] = [
    (Route::Inbox, "inbox"),
    (Route::Workspaces, "workspaces"),
    (Route::Agents, "agents"),
    (Route::Mesh, "mesh"),
    (Route::Automations, "automations"),
    (Route::Start, "setup"),
];

const SESSION_TABS: [(SessionTab, &str); 3] = [
    (SessionTab::Resolved, "resolved"),
    (SessionTab::Archived, "archived"),
    (SessionTab::All, "all"),
];

const SETTINGS_SECTIONS: [(SettingsTab, &str); 5] = [
    (SettingsTab::Appearance, "appearance"),
    (SettingsTab::Keybindings, "keybindings"),
    (SettingsTab::Providers, "providers"),
    (SettingsTab::Connectors, "connectors"),
    (SettingsTab::Profiles, "profiles"),
];

impl Route {
    /// The URL path (with its query) of the route, as the old web UI wrote
    /// it: `/`, `/sessions?tab=archived`, `/settings?section=providers`,
    /// `/sessions/<agent>/<session>`.
    pub(crate) fn path(&self) -> String {
        match self {
            Route::Start => "/".into(),
            Route::Sessions(SessionTab::Open) => "/sessions".into(),
            Route::Sessions(tab) => {
                let name = SESSION_TABS
                    .iter()
                    .find(|(t, _)| t == tab)
                    .map_or("all", |(_, n)| n);
                format!("/sessions?tab={name}")
            }
            Route::Settings(SettingsTab::General) => "/settings".into(),
            Route::Settings(tab) => {
                let name = SETTINGS_SECTIONS
                    .iter()
                    .find(|(t, _)| t == tab)
                    .map_or("general", |(_, n)| n);
                format!("/settings?section={name}")
            }
            Route::Session { agent, session } => {
                format!("/sessions/{}/{}", encode(agent), encode(session))
            }
            simple => {
                let name = SIMPLE
                    .iter()
                    .find(|(r, _)| r == simple)
                    .map_or("", |(_, n)| n);
                format!("/{name}")
            }
        }
    }

    /// The route of a URL path and query (`?a=b&c=d`, with or without the
    /// `?`). `None` for a path the app has no page for.
    pub(crate) fn parse(path: &str, query: &str) -> Option<Route> {
        let param = |name: &str| {
            query
                .trim_start_matches('?')
                .split('&')
                .find_map(|kv| kv.strip_prefix(name)?.strip_prefix('='))
                .map(decode)
        };
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        Some(match parts.as_slice() {
            [] => Route::Start,
            // An unknown tab (or an older `tab=filtered`) is the Open tab.
            ["sessions"] => Route::Sessions(
                param("tab")
                    .and_then(|name| {
                        SESSION_TABS
                            .iter()
                            .find(|(_, n)| *n == name)
                            .map(|(t, _)| *t)
                    })
                    .unwrap_or(SessionTab::Open),
            ),
            ["sessions", agent, session] => Route::Session {
                agent: decode(agent),
                session: decode(session),
            },
            ["settings"] => Route::Settings(
                param("section")
                    .and_then(|name| {
                        SETTINGS_SECTIONS
                            .iter()
                            .find(|(_, n)| *n == name)
                            .map(|(t, _)| *t)
                    })
                    .unwrap_or(SettingsTab::General),
            ),
            [name] => SIMPLE.iter().find(|(_, n)| n == name)?.0.clone(),
            _ => return None,
        })
    }

    pub(crate) fn page(&self) -> Page {
        match self {
            Route::Start => Page::Start,
            Route::Inbox => Page::Inbox,
            Route::Sessions(_) => Page::Sessions,
            Route::Workspaces => Page::Workspaces,
            Route::Agents => Page::Agents,
            Route::Mesh => Page::Mesh,
            Route::Automations => Page::Automations,
            Route::Settings(_) => Page::Settings,
            Route::Session { .. } => Page::Session,
        }
    }
}

/// Percent-encodes a path segment (everything but RFC 3986 unreserved).
fn encode(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (bytes[i], bytes.get(i + 1), bytes.get(i + 2)) {
            (b'%', Some(&h), Some(&l)) if hex(h).is_some() && hex(l).is_some() => {
                out.push((hex(h).unwrap() * 16 + hex(l).unwrap()) as u8);
                i += 3;
            }
            (b'+', ..) => {
                out.push(b' ');
                i += 1;
            }
            (b, ..) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What [`History::record`] did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Recorded {
    /// Already there.
    Same,
    /// A new entry, with this id.
    Pushed(u64),
    /// The current entry, with this id, now holds the route.
    Replaced(u64),
}

/// The back/forward history of the main window.
pub(crate) struct History {
    /// `(id, route)`, oldest first. Ids are unique (on the web across page
    /// loads too: the browser keeps entries of earlier loads).
    entries: Vec<(u64, Route)>,
    at: usize,
    next_id: u64,
    /// The current entry was just travelled to: the next recorded route
    /// takes its place instead of adding an entry (it is where the
    /// travel ended up, which may differ in detail from what was recorded).
    restoring: bool,
}

impl History {
    pub(crate) fn new(first: Route, first_id: u64) -> Self {
        Self {
            entries: vec![(first_id, first)],
            at: 0,
            next_id: first_id + 1,
            restoring: false,
        }
    }

    /// New entries take ids from `next` on (when it is past this history's).
    pub(crate) fn with_next_id(mut self, next: u64) -> Self {
        self.next_id = self.next_id.max(next);
        self
    }

    /// The window opened on a session still to be listed: where it lands
    /// takes the first entry's place, as a travel's destination does.
    pub(crate) fn opening(first: Route, first_id: u64) -> Self {
        Self {
            restoring: true,
            ..Self::new(first, first_id)
        }
    }

    /// The destination of a travel (or of the first view) was given up for
    /// somewhere else: that is a new entry, not the travelled one's.
    pub(crate) fn cancel_restore(&mut self) {
        self.restoring = false;
    }

    pub(crate) fn current(&self) -> &Route {
        &self.entries[self.at].1
    }

    pub(crate) fn current_id(&self) -> u64 {
        self.entries[self.at].0
    }

    /// The window is now at `route`.
    pub(crate) fn record(&mut self, route: Route) -> Recorded {
        if std::mem::take(&mut self.restoring) {
            self.entries[self.at].1 = route;
            return Recorded::Replaced(self.current_id());
        }
        if *self.current() == route {
            return Recorded::Same;
        }
        self.entries.truncate(self.at + 1);
        let id = self.next_id;
        self.next_id += 1;
        self.entries.push((id, route));
        if self.entries.len() > HISTORY_LIMIT {
            self.entries.remove(0);
        }
        self.at = self.entries.len() - 1;
        Recorded::Pushed(id)
    }

    pub(crate) fn can_go(&self, forward: bool) -> bool {
        if forward {
            self.at + 1 < self.entries.len()
        } else {
            self.at > 0
        }
    }

    /// Step back or forward; the route to show.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "the web walks the browser's")
    )]
    pub(crate) fn go(&mut self, forward: bool) -> Option<Route> {
        if !self.can_go(forward) {
            return None;
        }
        if forward {
            self.at += 1;
        } else {
            self.at -= 1;
        }
        self.restoring = true;
        Some(self.current().clone())
    }

    /// The browser travelled to its entry `id`, which shows `route`. An
    /// entry this history does not hold (one of an earlier page load, or
    /// fallen off the back) gets a slot of its own, never another's: ids
    /// grow with time, so it goes where its id sorts. `None` (an entry
    /// without one) gets a new id, which the next record writes to it.
    #[cfg_attr(not(target_family = "wasm"), allow(dead_code, reason = "web only"))]
    pub(crate) fn travelled(&mut self, id: Option<u64>, route: Route) {
        self.restoring = true;
        if let Some(at) = id.and_then(|id| self.entries.iter().position(|(i, _)| *i == id)) {
            self.at = at;
            return;
        }
        let id = id.unwrap_or(self.next_id);
        self.next_id = self.next_id.max(id + 1);
        let at = self.entries.partition_point(|(i, _)| *i < id);
        self.entries.insert(at, (id, route));
        self.at = at;
        // Over the limit: drop the end farthest from where it now is.
        if self.entries.len() > HISTORY_LIMIT {
            if self.at >= self.entries.len() / 2 {
                self.entries.remove(0);
                self.at -= 1;
            } else {
                self.entries.pop();
            }
        }
    }

    /// Drop the entries of `key`, a session that no longer exists.
    pub(crate) fn forget_session(&mut self, key: &SessionKey) {
        let gone = |r: &Route| {
            matches!(r, Route::Session { agent, session }
                if agent == key.agent.as_str() && session == key.session.as_str())
        };
        // Neighbours that become equal merge; the current entry, if it
        // goes, gives its place to the nearest one before it.
        let mut kept: Vec<(u64, Route)> = Vec::with_capacity(self.entries.len());
        let mut at = 0;
        for (i, entry) in std::mem::take(&mut self.entries).into_iter().enumerate() {
            if !gone(&entry.1) && kept.last().is_none_or(|last| last.1 != entry.1) {
                kept.push(entry);
            }
            if i == self.at {
                at = kept.len().saturating_sub(1);
            }
        }
        if kept.is_empty() {
            kept.push((self.next_id, Route::Start));
            self.next_id += 1;
        }
        self.at = at.min(kept.len() - 1);
        self.entries = kept;
    }
}

/// Navigation state of a main window.
pub(crate) struct Nav {
    pub(crate) history: History,
    /// How to open the sessions the history holds again.
    refs: HashMap<SessionKey, SessionRef>,
    /// Sessions deleted in this run: the browser may still travel to them.
    gone: HashSet<SessionKey>,
    /// Sessions the main window showed since the app started, the latest
    /// first, at most [`SHOWN_LIMIT`] (the palette's session order).
    pub(crate) shown: Vec<SessionKey>,
}

/// The most sessions `Nav::shown` remembers.
const SHOWN_LIMIT: usize = 100;

impl Nav {
    /// `key` is now shown: move it to the front.
    pub(crate) fn note_shown(&mut self, key: &SessionKey) {
        if self.shown.first() == Some(key) {
            return;
        }
        self.shown.retain(|k| k != key);
        self.shown.insert(0, key.clone());
        self.shown.truncate(SHOWN_LIMIT);
    }
}

impl Nav {
    /// `opening`: the window waits for a session to be listed; its URL
    /// stays as it is until then (a reload asks for the session again).
    pub(crate) fn new(first: Route, opening: bool) -> Self {
        // On the web the browser keeps entries of earlier page loads: new
        // ids start where no earlier load reached. A reloaded entry keeps
        // the id it has, so ids stay in the browser's order.
        let fresh = crate::util::now_ms().max(0.) as u64 * 1000;
        let first_id = browser::current_id().unwrap_or(fresh);
        browser::start(first_id, (!opening).then_some(&first));
        let history = if opening {
            History::opening(first, first_id)
        } else {
            History::new(first, first_id)
        };
        Self {
            history: history.with_next_id(fresh),
            refs: HashMap::new(),
            gone: HashSet::new(),
            shown: Vec::new(),
        }
    }
}

/// Where the app is told to go first: the URL on the web (also the older
/// `?page=` and `?session=` links), `--page` / `QMT_PAGE` and `QMT_SESSION`
/// natively.
pub(crate) fn initial_route(cx: &App) -> Option<Route> {
    #[cfg(target_family = "wasm")]
    {
        let _ = cx;
        let (path, query) = browser::location();
        let legacy = |name: &str| {
            query
                .trim_start_matches('?')
                .split('&')
                .find_map(|kv| kv.strip_prefix(name)?.strip_prefix('='))
                .map(decode)
        };
        if let Some(session) = legacy("session") {
            return Some(Route::Session {
                agent: String::new(),
                session,
            });
        }
        if let Some(page) = legacy("page") {
            return Route::parse(&page, "");
        }
        Route::parse(&path, &query)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        if let Ok(session) = std::env::var("QMT_SESSION") {
            return Some(Route::Session {
                agent: String::new(),
                session,
            });
        }
        let page = cx
            .try_global::<crate::CliArgs>()
            .and_then(|args| args.page.clone())
            .or_else(|| std::env::var("QMT_PAGE").ok())?;
        Route::parse(&page, "")
    }
}

/// Listen for the browser travelling through its history: each travel
/// calls `on_travel` with the entry's id (`None`: not one of ours).
#[cfg(target_family = "wasm")]
pub(crate) fn listen(window: &mut Window, cx: &mut Context<QmtApp>) {
    let (tx, rx) = async_channel::unbounded::<Option<u64>>();
    browser::on_popstate(move |id| {
        let _ = tx.try_send(id);
    });
    cx.spawn_in(window, async move |this, cx| {
        while let Ok(id) = rx.recv().await {
            if this
                .update_in(cx, |app, window, cx| app.on_browser_travel(id, window, cx))
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}

impl QmtApp {
    /// Where the window is, as the history records it. `None` where the
    /// history does not go: Setup, or a session still being started.
    pub(crate) fn current_route(&self, cx: &App) -> Option<Route> {
        Some(match self.page {
            Page::Start => Route::Start,
            Page::Inbox => Route::Inbox,
            // Filters matching no tab are not a place of their own.
            Page::Sessions => Route::Sessions(self.sessions.filters.tab()?),
            Page::Workspaces => Route::Workspaces,
            Page::Agents => Route::Agents,
            Page::Mesh => Route::Mesh,
            Page::Automations => Route::Automations,
            Page::Settings => Route::Settings(self.settings.tab),
            Page::Session => {
                let key = self.main_key(cx)?;
                Route::Session {
                    agent: url_agent(self.store.read(cx), key.agent.as_str()),
                    session: key.session.to_string(),
                }
            }
            Page::Setup => return None,
        })
    }

    /// Record where the window is now (each frame; see the module docs).
    pub(super) fn sync_route(&mut self, cx: &App) {
        // A deep-linked session not listed yet: the URL already says where.
        if self.start.pending_open.is_some() {
            return;
        }
        let Some(route) = self.current_route(cx) else {
            return;
        };
        if let Route::Session { .. } = route
            && let Some(r) = self.pane.read(cx).current_ref(cx)
        {
            self.nav.note_shown(&r.key);
            self.nav.refs.insert(r.key.clone(), r);
        }
        // The path is formatted only for a step, not every frame.
        match self.nav.history.record(route) {
            Recorded::Same => {}
            Recorded::Pushed(id) => browser::push(id, &self.nav.history.current().path()),
            Recorded::Replaced(id) => browser::replace(id, &self.nav.history.current().path()),
        }
    }

    /// Back (`forward`: forward) through the history.
    pub(super) fn navigate(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == Page::Setup {
            return;
        }
        #[cfg(target_family = "wasm")]
        {
            // The browser's history is the one to walk; its travel comes
            // back through `on_browser_travel`.
            let _ = (window, cx);
            browser::go(forward);
        }
        #[cfg(not(target_family = "wasm"))]
        if let Some(route) = self.nav.history.go(forward) {
            self.show_route(&route, window, cx);
        }
    }

    #[cfg(target_family = "wasm")]
    fn on_browser_travel(&mut self, id: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let (path, query) = browser::location();
        let route = Route::parse(&path, &query).unwrap_or(Route::Start);
        self.nav.history.travelled(id, route.clone());
        self.show_route(&route, window, cx);
    }

    /// Show `route` (history travel, or the first view).
    pub(crate) fn show_route(
        &mut self,
        route: &Route,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_palette(cx);
        // This travel replaces a session still waiting from an earlier one.
        self.start.pending_open = None;
        match route {
            Route::Sessions(tab) => self.sessions.filters.set_tab(*tab),
            Route::Settings(tab) => self.settings.tab = *tab,
            Route::Session { agent, session } => {
                let agent = agent_of_url(self.store.read(cx), agent);
                let key = SessionKey::new(agent.as_str(), session.as_str());
                // Deleted (even if the pane still holds it): the session
                // list instead, in this entry's place.
                if self.nav.gone.contains(&key) {
                    self.go(Page::Sessions, cx);
                    self.restore_focus(window, cx);
                    return;
                }
                if self.main_key(cx).as_ref() != Some(&key) {
                    self.open_route_session(&agent, session, cx);
                    self.restore_focus(window, cx);
                    return;
                }
            }
            _ => {}
        }
        self.go(route.page(), cx);
        self.restore_focus(window, cx);
    }

    /// Open the session of a route: as it was shown before, else as the
    /// session list knows it, else once the list has it.
    fn open_route_session(&mut self, agent: &str, session: &str, cx: &mut Context<Self>) {
        let key = SessionKey::new(agent, session);
        if let Some(target) = self.nav.refs.get(&key).cloned() {
            self.open_ref(target, cx);
            return;
        }
        let store = self.store.read(cx);
        let summary = if agent.is_empty() {
            store
                .all_sessions()
                .into_iter()
                .find(|s| s.id == session)
                .cloned()
        } else {
            store.session_summary(agent, session).cloned()
        };
        match summary {
            Some(s) => self.open_summary(&s, cx),
            None => {
                self.start.pending_open = Some(super::PendingOpen {
                    agent: (!agent.is_empty()).then(|| agent.to_owned()),
                    session: session.to_owned(),
                });
                cx.notify();
            }
        }
    }

    /// A dialog, popover or overlay is open over the page (Backspace then
    /// belongs to it, not to the history).
    pub(super) fn overlay_open(&self, cx: &App) -> bool {
        self.preview.is_some()
            || self.palette_ui.has_overlay()
            || self.side.menu.is_some()
            || self.settings.has_overlay(self.page == Page::Settings)
            || self.log_view.scope.is_some()
            || self.model_picker.read(cx).is_open()
            || self.start.has_overlay()
            || self.pane.read(cx).composer.options_open
            || self.confirm_undo.is_some()
            || self.fork.is_some()
            || self.worktree.is_some()
            || self.sessions.has_overlay()
            || self.agents.has_overlay()
            || self
                .mesh
                .has_overlay(self.join_open(cx), self.page == Page::Mesh)
            || self.delegates.open
            || self.workspace_overlay_open()
            || self.automation_overlay_open()
    }

    /// Give up on a session still to be opened: going elsewhere is a new
    /// history entry, not the one it was travelled to.
    pub(super) fn abandon_pending_open(&mut self) {
        if self.start.pending_open.take().is_some() {
            self.nav.history.cancel_restore();
        }
    }

    /// A session was deleted: the history no longer goes there.
    pub(super) fn forget_session(&mut self, key: &SessionKey) {
        self.nav.refs.remove(key);
        self.nav.gone.insert(key.clone());
        self.nav.history.forget_session(key);
    }

    /// F5 / Ctrl+R: fetch again what the page shows.
    pub(super) fn refresh_page(&mut self, cx: &mut Context<Self>) {
        let primary = self.store.read(cx).primary_agent();
        match self.page {
            Page::Setup => {}
            Page::Session => self.pane.update(cx, |pane, cx| pane.reload(cx)),
            Page::Automations => self.load_automations(true, cx),
            Page::Mesh | Page::Settings => {
                if self.page == Page::Settings && self.settings.tab == SettingsTab::Profiles {
                    self.refresh_templates();
                }
                if let Some(agent) = primary {
                    let providers =
                        self.page == Page::Settings && self.settings.tab == SettingsTab::Providers;
                    self.store.update(cx, |s, cx| {
                        s.refresh_extras(&agent, cx);
                        if providers {
                            s.load_accounts(&agent, true, cx);
                        }
                    });
                }
            }
            Page::Start | Page::Inbox | Page::Sessions | Page::Workspaces | Page::Agents => {
                self.store.update(cx, |s, cx| s.refresh_all(cx))
            }
        }
        cx.notify();
    }
}

/// The browser's location and history; nothing natively.
mod browser {
    use super::Route;

    #[cfg(target_family = "wasm")]
    mod imp {
        use wasm_bindgen::JsCast as _;
        use wasm_bindgen::prelude::*;

        fn history() -> Option<web_sys::History> {
            web_sys::window()?.history().ok()
        }

        pub(in crate::ui::nav) fn location() -> (String, String) {
            let Some(location) = web_sys::window().map(|w| w.location()) else {
                return ("/".into(), String::new());
            };
            (
                location.pathname().unwrap_or_else(|_| "/".into()),
                location.search().unwrap_or_default(),
            )
        }

        /// The id the current entry was tagged with (by an earlier load).
        pub(in crate::ui::nav) fn current_id() -> Option<u64> {
            let id = history()?.state().ok()?.as_f64()?;
            (id.is_finite() && id >= 0.).then_some(id as u64)
        }

        /// Tag the current entry with `id`, leaving its URL as it is.
        pub(in crate::ui::nav) fn tag(id: u64) {
            if let Some(history) = history() {
                let _ = history.replace_state(&JsValue::from_f64(id as f64), "");
            }
        }

        pub(in crate::ui::nav) fn write(push: bool, id: u64, path: &str) {
            let Some(history) = history() else {
                return;
            };
            let path = super::keep_params(path, &location().1);
            let state = JsValue::from_f64(id as f64);
            let _ = if push {
                history.push_state_with_url(&state, "", Some(&path))
            } else {
                history.replace_state_with_url(&state, "", Some(&path))
            };
        }

        pub(in crate::ui::nav) fn go(forward: bool) {
            if let Some(history) = history() {
                let _ = if forward {
                    history.forward()
                } else {
                    history.back()
                };
            }
        }

        pub(in crate::ui::nav) fn on_popstate(f: impl Fn(Option<u64>) + 'static) {
            let Some(window) = web_sys::window() else {
                return;
            };
            let closure = Closure::<dyn Fn(web_sys::PopStateEvent)>::new(
                move |event: web_sys::PopStateEvent| {
                    f(event.state().as_f64().map(|id| id as u64));
                },
            );
            let _ = window
                .add_event_listener_with_callback("popstate", closure.as_ref().unchecked_ref());
            // Lives as long as the page.
            closure.forget();
        }
    }

    #[cfg(target_family = "wasm")]
    pub(in crate::ui::nav) use imp::{go, location, on_popstate};

    /// Parameters of the page rather than of a route, carried into every
    /// URL: `agent` (the server to talk to) and `theme`.
    #[cfg_attr(
        not(any(target_family = "wasm", test)),
        allow(dead_code, reason = "read by the web build and tests only")
    )]
    const KEPT: [&str; 2] = ["agent", "theme"];

    /// `path` with the [`KEPT`] parameters of the current `query` added.
    #[cfg_attr(
        not(any(target_family = "wasm", test)),
        allow(dead_code, reason = "read by the web build and tests only")
    )]
    pub(in crate::ui::nav) fn keep_params(path: &str, query: &str) -> String {
        let kept: Vec<&str> = query
            .trim_start_matches('?')
            .split('&')
            .filter(|kv| {
                KEPT.iter()
                    .any(|k| kv.strip_prefix(k).is_some_and(|v| v.starts_with('=')))
            })
            .collect();
        if kept.is_empty() {
            return path.to_owned();
        }
        let sep = if path.contains('?') { '&' } else { '?' };
        format!("{path}{sep}{}", kept.join("&"))
    }

    /// The id the current entry holds from an earlier load of the page.
    pub(in crate::ui::nav) fn current_id() -> Option<u64> {
        #[cfg(target_family = "wasm")]
        return imp::current_id();
        #[cfg(not(target_family = "wasm"))]
        None
    }

    /// The first entry holds `id`, and its URL becomes `first`'s (a legacy
    /// or unknown URL is rewritten). `None`: the URL stays, as a session it
    /// names is still to be listed; it is rewritten once that opens.
    pub(in crate::ui::nav) fn start(id: u64, first: Option<&Route>) {
        let Some(first) = first else {
            #[cfg(target_family = "wasm")]
            imp::tag(id);
            return;
        };
        replace(id, &first.path());
    }

    pub(in crate::ui::nav) fn push(id: u64, path: &str) {
        #[cfg(target_family = "wasm")]
        imp::write(true, id, path);
        let _ = (id, path);
    }

    pub(in crate::ui::nav) fn replace(id: u64, path: &str) {
        #[cfg(target_family = "wasm")]
        imp::write(false, id, path);
        let _ = (id, path);
    }
}

#[cfg(test)]
mod tests {
    use super::{History, Recorded, Route, SessionTab, SettingsTab};
    use crate::session::open::SessionKey;

    fn session(id: &str) -> Route {
        Route::Session {
            agent: "agent-a".into(),
            session: id.into(),
        }
    }

    #[test]
    fn paths_round_trip_and_match_the_old_web_ui() {
        let cases = [
            (Route::Start, "/"),
            (Route::Inbox, "/inbox"),
            (Route::Sessions(SessionTab::Open), "/sessions"),
            (
                Route::Sessions(SessionTab::Archived),
                "/sessions?tab=archived",
            ),
            (Route::Workspaces, "/workspaces"),
            (Route::Agents, "/agents"),
            (Route::Mesh, "/mesh"),
            (Route::Automations, "/automations"),
            (Route::Settings(SettingsTab::General), "/settings"),
            (
                Route::Settings(SettingsTab::Providers),
                "/settings?section=providers",
            ),
            (
                Route::Session {
                    agent: "qmtcode-embedded".into(),
                    session: "01a2-b3".into(),
                },
                "/sessions/qmtcode-embedded/01a2-b3",
            ),
        ];
        for (route, path) in cases {
            assert_eq!(route.path(), path);
            let (p, q) = path.split_once('?').unwrap_or((path, ""));
            assert_eq!(Route::parse(p, q), Some(route), "{path}");
        }
        // Odd characters survive the trip.
        let odd = Route::Session {
            agent: "my agent/1".into(),
            session: "s?#%".into(),
        };
        assert_eq!(odd.path(), "/sessions/my%20agent%2F1/s%3F%23%25");
        assert_eq!(Route::parse(&odd.path(), ""), Some(odd));
        // Trailing slashes, unknown pages and the old setup page.
        assert_eq!(Route::parse("/mesh/", ""), Some(Route::Mesh));
        assert_eq!(Route::parse("/setup", "?step=model"), Some(Route::Start));
        assert_eq!(Route::parse("/nope", ""), None);
        assert_eq!(
            Route::parse("/settings", "section=nope"),
            Some(Route::Settings(SettingsTab::General))
        );
        // An older custom-filter URL is the Open tab.
        assert_eq!(
            Route::parse("/sessions", "tab=filtered"),
            Some(Route::Sessions(SessionTab::Open))
        );
    }

    #[test]
    fn a_window_opening_on_a_session_lands_in_the_first_entry() {
        // Once the session opens, it takes the first entry's place.
        let mut h = History::opening(Route::Start, 10);
        assert_eq!(h.record(session("s1")), Recorded::Replaced(10));
        assert!(!h.can_go(false));
        // Given up for somewhere else: a new entry after it.
        let mut h = History::opening(Route::Start, 10);
        h.cancel_restore();
        assert_eq!(h.record(Route::Mesh), Recorded::Pushed(11));
        assert_eq!(h.go(false), Some(Route::Start));
    }

    #[test]
    fn an_unknown_browser_entry_gets_a_slot_of_its_own() {
        let mut h = History::new(Route::Inbox, 100);
        h.record(Route::Mesh); // 101
        // The browser goes back to an entry of an earlier page load.
        h.travelled(Some(50), Route::Agents);
        assert_eq!(h.record(Route::Agents), Recorded::Replaced(50));
        // It sorts before this load's entries, which keep theirs.
        assert!(!h.can_go(false));
        assert_eq!(h.go(true), Some(Route::Inbox));
        assert_eq!(h.record(Route::Inbox), Recorded::Replaced(100));
        assert_eq!(h.go(true), Some(Route::Mesh));
        assert_eq!(h.record(Route::Mesh), Recorded::Replaced(101));
        // An entry without an id gets a new one, after every other.
        h.travelled(None, Route::Automations);
        assert_eq!(h.record(Route::Automations), Recorded::Replaced(102));
        assert!(!h.can_go(true));
        assert_eq!(h.go(false), Some(Route::Mesh));
    }

    #[test]
    fn urls_keep_the_page_parameters() {
        use super::browser::keep_params;
        assert_eq!(keep_params("/mesh", "?page=mesh"), "/mesh");
        assert_eq!(
            keep_params("/settings?section=providers", "?agent=h:1&x=2&theme=dark"),
            "/settings?section=providers&agent=h:1&theme=dark"
        );
        assert_eq!(keep_params("/", "agentx=1"), "/");
    }

    #[test]
    fn history_pushes_dedupes_and_walks() {
        let mut h = History::new(Route::Start, 10);
        assert_eq!(h.record(Route::Start), Recorded::Same);
        assert_eq!(h.record(Route::Mesh), Recorded::Pushed(11));
        assert_eq!(h.record(session("s1")), Recorded::Pushed(12));
        assert_eq!(h.go(false), Some(Route::Mesh));
        // The travel's destination takes the entry's place, no new entry.
        assert_eq!(h.record(Route::Mesh), Recorded::Replaced(11));
        assert_eq!(h.go(false), Some(Route::Start));
        assert!(!h.can_go(false));
        assert_eq!(h.go(true), Some(Route::Mesh));
        h.record(Route::Mesh);
        // Going somewhere new drops what was ahead.
        assert_eq!(h.record(Route::Inbox), Recorded::Pushed(13));
        assert!(!h.can_go(true));
        assert_eq!(h.go(false), Some(Route::Mesh));
    }

    #[test]
    fn history_is_bounded() {
        let mut h = History::new(Route::Start, 0);
        for i in 0..150 {
            h.record(session(&i.to_string()));
        }
        let mut steps = 0;
        while h.go(false).is_some() {
            h.record(h.current().clone());
            steps += 1;
        }
        assert_eq!(steps, super::HISTORY_LIMIT - 1);
    }

    #[test]
    fn a_deleted_session_leaves_the_history() {
        let mut h = History::new(Route::Start, 0);
        h.record(session("gone"));
        h.record(Route::Mesh);
        h.record(session("gone"));
        h.record(Route::Inbox);
        h.forget_session(&SessionKey::new("agent-a", "gone"));
        // Start, Mesh, Inbox (the two Mesh-adjacent entries do not repeat).
        assert_eq!(h.current(), &Route::Inbox);
        assert_eq!(h.go(false), Some(Route::Mesh));
        h.record(Route::Mesh);
        assert_eq!(h.go(false), Some(Route::Start));
    }

    #[test]
    fn shown_order_moves_the_session_to_the_front() {
        let key = |s: &str| SessionKey::new("a", s);
        let mut nav = super::Nav::new(Route::Start, false);
        for s in ["A", "B", "A"] {
            nav.note_shown(&key(s));
        }
        assert_eq!(nav.shown, [key("A"), key("B")]);
        // Shown again while first: nothing moves.
        nav.note_shown(&key("A"));
        assert_eq!(nav.shown, [key("A"), key("B")]);
        // Never more than 100 keys, the oldest dropped.
        for i in 0..150 {
            nav.note_shown(&key(&format!("s{i}")));
        }
        assert_eq!(nav.shown.len(), 100);
        assert_eq!(nav.shown[0], key("s149"));
        assert!(!nav.shown.contains(&key("A")));
    }

    mod app {
        use super::super::super::{Page, QmtApp, SessionTab, settings::SettingsTab};
        use super::Route;
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{
            AnyWindowHandle, AppContext as _, Entity, TestAppContext, VisualTestContext,
        };

        struct Rig {
            handle: AnyWindowHandle,
            app: Entity<QmtApp>,
            /// Methods the app sent to the agent.
            requests: async_channel::Receiver<String>,
        }

        fn rig(cx: &mut TestAppContext) -> Rig {
            cx.update(|cx| {
                gpui_kit::init(cx);
                crate::ui::bind_keys(cx);
                crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
            });
            let mut store = crate::store::launch::models_fixture(0);
            let (_rpc, requests) = store.rpc_for_test("test-agent");
            let store = cx.update(|cx| cx.new(|_| store));
            let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            });
            let rig = Rig {
                handle,
                app,
                requests,
            };
            // Off the Start prompt: Backspace is for the page, not a field.
            update(cx, &rig, |app, window, cx| {
                app.go(Page::Start, cx);
                app.app_focus.focus(window, cx);
            });
            rig
        }

        /// `f` on the app, then a frame (which records the route).
        fn update(
            cx: &mut TestAppContext,
            rig: &Rig,
            f: impl FnOnce(&mut QmtApp, &mut gpui_kit::Window, &mut gpui_kit::Context<QmtApp>),
        ) {
            cx.update_window(rig.handle, |_, window, cx| {
                rig.app.update(cx, |app, cx| f(app, window, cx));
                window.render_frame(cx);
            })
            .unwrap();
        }

        fn keys(cx: &mut TestAppContext, rig: &Rig, keys: &str) {
            VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes(keys);
            update(cx, rig, |_, _, _| {});
        }

        fn route(cx: &mut TestAppContext, rig: &Rig) -> Option<Route> {
            rig.app.read_with(cx, |app, cx| app.current_route(cx))
        }

        fn walk(cx: &mut TestAppContext, rig: &Rig, forward: bool) {
            update(cx, rig, |app, window, cx| app.navigate(forward, window, cx));
        }

        #[gpui_kit::test]
        fn pages_tabs_and_sections_are_history_steps(cx: &mut TestAppContext) {
            let rig = rig(cx);
            update(cx, &rig, |app, _, cx| app.go(Page::Sessions, cx));
            update(cx, &rig, |app, _, cx| {
                app.sessions.filters.set_tab(SessionTab::Archived);
                cx.notify();
            });
            update(cx, &rig, |app, _, cx| {
                app.settings.tab = SettingsTab::Providers;
                app.go(Page::Settings, cx);
            });
            update(cx, &rig, |app, _, cx| {
                app.settings.tab = SettingsTab::Appearance;
                cx.notify();
            });
            let expect = [
                Route::Settings(SettingsTab::Providers),
                Route::Sessions(SessionTab::Archived),
                Route::Sessions(SessionTab::Open),
                Route::Start,
            ];
            for step in expect {
                walk(cx, &rig, false);
                assert_eq!(route(cx, &rig), Some(step));
            }
            // Nothing before the first view.
            walk(cx, &rig, false);
            assert_eq!(route(cx, &rig), Some(Route::Start));
            walk(cx, &rig, true);
            walk(cx, &rig, true);
            assert_eq!(route(cx, &rig), Some(Route::Sessions(SessionTab::Archived)));
            // Somewhere new drops the steps ahead.
            update(cx, &rig, |app, _, cx| app.go(Page::Mesh, cx));
            walk(cx, &rig, true);
            assert_eq!(route(cx, &rig), Some(Route::Mesh));
        }

        #[gpui_kit::test]
        fn back_returns_to_a_session_opened_before(cx: &mut TestAppContext) {
            let rig = rig(cx);
            update(cx, &rig, |app, _, cx| {
                app.open_session("test-agent", "s-42", "/w", "Fix the parser", cx)
            });
            update(cx, &rig, |app, _, cx| app.go(Page::Mesh, cx));
            walk(cx, &rig, false);
            assert_eq!(
                route(cx, &rig),
                Some(Route::Session {
                    agent: "test-agent".into(),
                    session: "s-42".into()
                })
            );
            let title = rig
                .app
                .read_with(cx, |app, cx| app.main_view(cx).map(|v| v.title.clone()));
            assert_eq!(title.as_deref(), Some("Fix the parser"));
        }

        #[gpui_kit::test]
        fn backspace_walks_the_history_outside_text_fields(cx: &mut TestAppContext) {
            let rig = rig(cx);
            update(cx, &rig, |app, _, cx| app.go(Page::Inbox, cx));
            update(cx, &rig, |app, _, cx| app.go(Page::Mesh, cx));
            keys(cx, &rig, "backspace");
            assert_eq!(route(cx, &rig), Some(Route::Inbox));
            keys(cx, &rig, "shift-backspace");
            assert_eq!(route(cx, &rig), Some(Route::Mesh));
            // In a text field it edits the text.
            update(cx, &rig, |app, window, cx| {
                app.go(Page::Start, cx);
                app.start.prompt.update(cx, |s, cx| s.focus(window, cx));
            });
            VisualTestContext::from_window(rig.handle, cx).simulate_input("abc");
            keys(cx, &rig, "backspace");
            assert_eq!(route(cx, &rig), Some(Route::Start));
            let text = rig
                .app
                .read_with(cx, |app, cx| app.start.prompt.read(cx).value().to_string());
            assert_eq!(text, "ab");
            // An open dialog keeps it too.
            update(cx, &rig, |app, window, cx| {
                app.app_focus.focus(window, cx);
                app.settings.confirm_reset = true;
            });
            keys(cx, &rig, "backspace");
            assert_eq!(route(cx, &rig), Some(Route::Start));
        }

        /// A sharing dialog on the Mesh page keeps Backspace from leaving it.
        #[gpui_kit::test]
        fn backspace_stays_under_a_sharing_dialog(cx: &mut TestAppContext) {
            let rig = rig(cx);
            update(cx, &rig, |app, _, cx| app.go(Page::Inbox, cx));
            update(cx, &rig, |app, _, cx| app.go(Page::Mesh, cx));
            update(cx, &rig, |app, window, cx| app.app_focus.focus(window, cx));
            // An open sharing dialog is an overlay (checked before a frame:
            // this fixture has no sharing data, so a frame closes it).
            let covered = rig.app.update(cx, |app, cx| {
                app.mesh
                    .sharing
                    .open_models_modal_for_test("peer-a", "codex");
                app.overlay_open(cx)
            });
            assert!(covered);
            // Closed, Backspace goes back again.
            update(cx, &rig, |app, _, _| {
                app.mesh.sharing.close_editor();
            });
            assert!(!rig.app.update(cx, |app, cx| app.overlay_open(cx)));
            keys(cx, &rig, "backspace");
            assert_eq!(route(cx, &rig), Some(Route::Inbox));
        }

        #[gpui_kit::test]
        fn alt_arrows_and_f5(cx: &mut TestAppContext) {
            let rig = rig(cx);
            if cx.update(|cx| cx.platform_info().is_mac()) {
                return;
            }
            update(cx, &rig, |app, _, cx| app.go(Page::Inbox, cx));
            update(cx, &rig, |app, _, cx| app.go(Page::Mesh, cx));
            keys(cx, &rig, "alt-left");
            assert_eq!(route(cx, &rig), Some(Route::Inbox));
            keys(cx, &rig, "alt-right");
            assert_eq!(route(cx, &rig), Some(Route::Mesh));
            // F5 on Agents fetches the agents' state again.
            update(cx, &rig, |app, _, cx| app.go(Page::Agents, cx));
            cx.run_until_parked();
            while rig.requests.try_recv().is_ok() {}
            keys(cx, &rig, "f5");
            cx.run_until_parked();
            let sent: Vec<String> = std::iter::from_fn(|| rig.requests.try_recv().ok()).collect();
            assert!(!sent.is_empty(), "F5 sent nothing");
        }

        /// The menus that are not dialogs keep Backspace too: the header's
        /// agent picker on Automations, a provider's sign-in methods.
        #[gpui_kit::test]
        fn backspace_stays_under_open_menus(cx: &mut TestAppContext) {
            let rig = rig(cx);
            update(cx, &rig, |app, _, cx| app.go(Page::Inbox, cx));
            update(cx, &rig, |app, window, cx| {
                app.go(Page::Automations, cx);
                app.app_focus.focus(window, cx);
                app.open_agent_picker_for_test();
            });
            keys(cx, &rig, "backspace");
            assert_eq!(route(cx, &rig), Some(Route::Automations));
            update(cx, &rig, |app, window, cx| {
                app.settings.tab = SettingsTab::Providers;
                app.go(Page::Settings, cx);
                app.app_focus.focus(window, cx);
                app.settings.method_menu = Some("codex".into());
            });
            keys(cx, &rig, "backspace");
            assert_eq!(
                route(cx, &rig),
                Some(Route::Settings(SettingsTab::Providers))
            );
            update(cx, &rig, |app, _, _| app.settings.method_menu = None);
            keys(cx, &rig, "backspace");
            assert_eq!(route(cx, &rig), Some(Route::Automations));
        }

        /// Filters that match no tab have no entry of their own; Back from
        /// elsewhere returns to the tab they started from.
        #[gpui_kit::test]
        fn custom_session_filters_are_not_a_history_step(cx: &mut TestAppContext) {
            let rig = rig(cx);
            update(cx, &rig, |app, _, cx| app.go(Page::Sessions, cx));
            update(cx, &rig, |app, _, cx| {
                app.sessions.filters.resolution = super::super::super::ResolutionFilter::Any;
                cx.notify();
            });
            assert_eq!(route(cx, &rig), None);
            update(cx, &rig, |app, _, cx| app.go(Page::Mesh, cx));
            walk(cx, &rig, false);
            assert_eq!(route(cx, &rig), Some(Route::Sessions(SessionTab::Open)));
            walk(cx, &rig, false);
            assert_eq!(route(cx, &rig), Some(Route::Start));
        }

        fn ghost() -> Route {
            Route::Session {
                agent: "test-agent".into(),
                session: "s-ghost".into(),
            }
        }

        /// Going elsewhere while Back waits for a session not listed yet
        /// is a new entry; the session's entry stays for the next Back.
        #[gpui_kit::test]
        fn leaving_a_waiting_session_keeps_its_entry(cx: &mut TestAppContext) {
            let rig = rig(cx);
            update(cx, &rig, |app, _, cx| {
                app.open_session("test-agent", "s-ghost", "/w", "Ghost", cx)
            });
            update(cx, &rig, |app, _, cx| app.go(Page::Mesh, cx));
            // Another session in the pane, so going back must open it again.
            update(cx, &rig, |app, _, cx| {
                app.open_session("test-agent", "s-42", "/w", "Fix the parser", cx)
            });
            update(cx, &rig, |app, _, cx| app.go(Page::Mesh, cx));
            // Its session is not listed, and nothing remembers how to open it.
            update(cx, &rig, |app, _, _| app.nav.refs.clear());
            for _ in 0..3 {
                walk(cx, &rig, false);
            }
            assert!(
                rig.app
                    .read_with(cx, |app, _| app.start.pending_open.is_some())
            );
            update(cx, &rig, |app, _, cx| app.go(Page::Inbox, cx));
            assert_eq!(route(cx, &rig), Some(Route::Inbox));
            walk(cx, &rig, false);
            assert_eq!(
                rig.app
                    .read_with(cx, |app, _| app.nav.history.current().clone()),
                ghost()
            );
        }

        /// Opening another session drops one still waiting to be listed,
        /// so the list arriving later does not switch to it.
        #[gpui_kit::test]
        fn opening_a_session_drops_a_waiting_one(cx: &mut TestAppContext) {
            let rig = rig(cx);
            update(cx, &rig, |app, window, cx| {
                app.show_route(&ghost(), window, cx)
            });
            assert!(
                rig.app
                    .read_with(cx, |app, _| app.start.pending_open.is_some())
            );
            update(cx, &rig, |app, _, cx| {
                app.open_session("test-agent", "s-42", "/w", "Fix the parser", cx)
            });
            assert!(
                rig.app
                    .read_with(cx, |app, _| app.start.pending_open.is_none())
            );
        }

        /// The browser can still travel to a deleted session's entry: it
        /// shows the session list instead of waiting for it.
        #[gpui_kit::test]
        fn a_deleted_sessions_entry_shows_the_session_list(cx: &mut TestAppContext) {
            let rig = rig(cx);
            update(cx, &rig, |app, _, cx| {
                app.open_session("test-agent", "s-42", "/w", "Fix the parser", cx)
            });
            update(cx, &rig, |app, _, cx| app.go(Page::Mesh, cx));
            update(cx, &rig, |app, _, _| {
                app.forget_session(&crate::session::open::SessionKey::new("test-agent", "s-42"))
            });
            let gone = Route::Session {
                agent: "test-agent".into(),
                session: "s-42".into(),
            };
            update(cx, &rig, |app, window, cx| {
                app.show_route(&gone, window, cx)
            });
            assert!(
                rig.app
                    .read_with(cx, |app, _| app.start.pending_open.is_none())
            );
            assert_eq!(route(cx, &rig), Some(Route::Sessions(SessionTab::Open)));
        }
    }

    #[test]
    fn a_browser_travel_to_a_known_entry_returns_to_it() {
        let mut h = History::new(Route::Start, 100);
        h.record(Route::Mesh);
        h.travelled(Some(100), Route::Start);
        assert_eq!(h.current(), &Route::Start);
        assert_eq!(h.record(Route::Start), Recorded::Replaced(100));
        // An entry of an earlier page load is not this one.
        h.travelled(Some(7), Route::Agents);
        assert_eq!(h.current(), &Route::Agents);
        assert_eq!(h.current_id(), 7);
        assert_eq!(h.go(true), Some(Route::Start));
        assert_eq!(h.current_id(), 100);
    }

    /// A → B → C, Back to B, reload: the reloaded page keeps B's id, so
    /// Forward to C sorts after it, and a new step from B drops C as the
    /// browser does.
    #[test]
    fn a_reload_mid_history_keeps_browser_order() {
        // First load: A=100, B=101, C=102; the browser is back on B.
        // Reload on B: it keeps its id; new entries take fresh ones.
        let mut h = History::new(Route::Inbox, 101).with_next_id(5_000);
        h.travelled(Some(102), Route::Mesh);
        assert_eq!(h.record(Route::Mesh), Recorded::Replaced(102));
        assert_eq!(h.go(false), Some(Route::Inbox));
        assert_eq!(h.record(Route::Inbox), Recorded::Replaced(101));
        h.travelled(Some(100), Route::Agents);
        assert_eq!(h.record(Route::Agents), Recorded::Replaced(100));
        // A, B, C in the browser's order.
        assert_eq!(h.go(true), Some(Route::Inbox));
        h.record(Route::Inbox);
        assert_eq!(h.go(true), Some(Route::Mesh));
        h.record(Route::Mesh);
        assert!(!h.can_go(true));
        // Back on B, somewhere new: C is dropped, the new entry is fresh.
        h.travelled(Some(101), Route::Inbox);
        h.record(Route::Inbox);
        assert_eq!(h.record(Route::Automations), Recorded::Pushed(5_000));
        assert!(!h.can_go(true));
        assert_eq!(h.go(false), Some(Route::Inbox));
        h.record(Route::Inbox);
        assert_eq!(h.go(false), Some(Route::Agents));
    }

    /// The history never holds more than its limit, even when the browser
    /// travels to entries it does not know.
    #[test]
    fn unknown_entries_keep_the_history_bounded() {
        let mut h = History::new(Route::Start, 1_000);
        for i in 0..super::HISTORY_LIMIT as u64 {
            h.travelled(Some(i), Route::Mesh);
            h.record(Route::Mesh);
        }
        while h.go(false).is_some() {
            h.record(h.current().clone());
        }
        let mut len = 1;
        while h.go(true).is_some() {
            h.record(h.current().clone());
            len += 1;
        }
        assert_eq!(len, super::HISTORY_LIMIT);
    }
}
