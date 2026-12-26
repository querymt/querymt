//! The quick panel: a floating conversation window summoned from anywhere
//! (design D7). Desktop only; none of this is compiled for the web.
//!
//! [`QuickHost`] outlives every window. It owns the store handle, what the
//! panel showed when it was last dismissed ([`QuickState`]) and the window
//! while it is open. Each opening builds a new window and pane from that
//! state; closing writes the session and the draft back.

pub(crate) mod activity;
pub(crate) mod chrome;
pub(crate) mod edge;
// Pure; only the macOS renderer uses it outside its tests.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "used on macOS only")
)]
pub(crate) mod edge_plan;
pub(crate) mod hotkey;
pub(crate) mod hud;
pub(crate) mod instance;
pub(crate) mod links;
mod panel;
mod tray;
#[cfg(target_os = "linux")]
mod wayland;

use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use gpui_kit::*;

use crate::session::open::{OpenSession, SessionRef};
use crate::store::AgentsStore;
use crate::store::prefs::QuickPrefs;
use crate::ui::{QmtApp, SessionPaneEvent};
use hotkey::Hotkey;
pub(crate) use hotkey::HotkeyStatus;
#[cfg(test)]
pub(crate) use panel::{MAX_HEIGHT, WIDTH};
pub(crate) use panel::{QuickPanel, QuickPanelEvent};
use tray::Tray;

/// Requests from outside the UI: the shortcut, the tray menu and a second
/// instance of the app. They share one bounded channel that a foreground
/// loop awaits.
#[derive(Debug)]
pub(crate) enum Signal {
    /// Show the panel, or close it when it is open.
    TogglePanel,
    /// Bring the main window forward, reopening it when closed.
    OpenMain { activation_token: Option<String> },
    /// A `qmt://` link: bring the main window forward and open the Join
    /// dialog with it. Nothing is joined until the user presses `Join`.
    Join(String),
    /// End the app.
    Quit,
    /// The portal answered a request to bind `shortcut`.
    #[cfg_attr(
        not(target_os = "linux"),
        allow(dead_code, reason = "the portal binding is made on Linux only")
    )]
    PortalBound {
        shortcut: String,
        result: Result<(), String>,
    },
}

/// Capacity of the signal channel; a press that finds it full is dropped.
const SIGNAL_QUEUE: usize = 8;

/// How long the panel stays closed before its next opening starts on a new,
/// empty quick chat and its session is released.
pub(crate) const RELEASE_AFTER: Duration = Duration::from_secs(15 * 60);

/// What the user chose in the panel for its next quick chat. These are the
/// panel's own: the start page's launch defaults are not changed by them.
/// The model is not among them: it is the mode's model (mode-models).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Picks {
    /// Working folder.
    pub(crate) cwd: Option<String>,
    /// Reasoning effort.
    pub(crate) reasoning: Option<String>,
    /// Agent mode, by id.
    pub(crate) mode: Option<String>,
}

/// What the panel remembers while it is closed.
#[derive(Default)]
pub(crate) struct QuickState {
    /// The conversation the panel showed. The strong handle keeps it open
    /// while no window shows it.
    pub(crate) session: Option<Entity<OpenSession>>,
    /// Text written for the next quick chat (a session's draft is in the
    /// store).
    pub(crate) draft: String,
    /// Model, folder and reasoning effort picked for the next quick chat.
    pub(crate) picks: Picks,
    /// When the panel was dismissed; `None` while it is open.
    pub(crate) hidden_at: Option<Instant>,
}

impl QuickState {
    /// The panel closed at `now` showing `session`, with `draft` written for
    /// the next quick chat.
    pub(crate) fn hide(
        &mut self,
        session: Option<Entity<OpenSession>>,
        draft: String,
        now: Instant,
    ) {
        self.session = session;
        self.draft = draft;
        self.hidden_at = Some(now);
    }

    /// Drop the session and the draft when the panel has been closed for
    /// [`RELEASE_AFTER`]. True when it did.
    pub(crate) fn release_if_due(&mut self, now: Instant) -> bool {
        match self.hidden_at {
            Some(at) if now.saturating_duration_since(at) >= RELEASE_AFTER => {
                self.session = None;
                self.draft.clear();
                self.picks = Picks::default();
                self.hidden_at = None;
                true
            }
            _ => false,
        }
    }

    /// What a window opened at `now` starts with. The window takes over the
    /// session, so the state holds nothing until the window closes.
    pub(crate) fn resume(&mut self, now: Instant) -> Resume {
        self.release_if_due(now);
        self.hidden_at = None;
        Resume {
            session: self.session.take(),
            draft: std::mem::take(&mut self.draft),
            picks: std::mem::take(&mut self.picks),
        }
    }
}

/// What a window opens with.
#[derive(Clone)]
pub(crate) struct Resume {
    pub(crate) session: Option<Entity<OpenSession>>,
    pub(crate) draft: String,
    pub(crate) picks: Picks,
}

/// The open panel window.
struct OpenPanel {
    window: AnyWindowHandle,
    view: Entity<QuickPanel>,
    _events: Subscription,
}

/// A panel window that is opening: the task that resolves it, and the
/// session and draft it will open with. When the opening fails or is
/// cancelled they are back in the state.
///
/// Cancelling does not rely on dropping the task: a window request that has
/// already been made can still complete, so the opening is marked and the
/// window it yields is closed in the completion path (design D5, first risk).
struct PanelOpening {
    _task: Task<()>,
    resume: Resume,
    cancelled: bool,
    /// Shown again after its resume had expired: the window this opening
    /// builds still holds the expired session and draft, so it stays
    /// cancelled and a fresh opening starts once it resolves.
    reopen: bool,
    /// The resume this opening was built with was released while it was
    /// cancelled: it is never taken back, even once the state no longer
    /// remembers the expiry.
    expired: bool,
}

impl PanelOpening {
    /// The panel will be shown once this opening (or its replacement) resolves.
    fn showing(&self) -> bool {
        !self.cancelled || self.reopen
    }
}

/// The panel that asked to hand its session to the main window, as it was
/// when it asked. The hand-off closes it only if it still shows that: work
/// done in it while the main window was reopening is not thrown away.
pub(crate) struct HandoffFrom {
    pub(crate) panel: EntityId,
    pub(crate) session: Option<EntityId>,
    pub(crate) draft: String,
}

impl HandoffFrom {
    fn of(view: &Entity<QuickPanel>, cx: &App) -> Self {
        let kept = view.read(cx).kept(cx);
        Self {
            panel: view.entity_id(),
            session: kept.session.map(|s| s.entity_id()),
            draft: view.read(cx).typed(cx),
        }
    }

    /// `view` is the asking panel and still shows what it asked with.
    fn matches(&self, view: &Entity<QuickPanel>, cx: &App) -> bool {
        if view.entity_id() != self.panel {
            return false;
        }
        let kept = view.read(cx).kept(cx);
        kept.session.map(|s| s.entity_id()) == self.session && view.read(cx).typed(cx) == self.draft
    }
}

/// What a main-window request does once the window is open (design D4).
type MainRequest =
    Box<dyn FnOnce(&mut QuickHost, AnyWindowHandle, Entity<QmtApp>, &mut Context<QuickHost>)>;

pub(crate) struct QuickHost {
    store: Entity<AgentsStore>,
    state: QuickState,
    panel: Option<OpenPanel>,
    /// The main window, while it is known to be open.
    main: Option<(AnyWindowHandle, Entity<QmtApp>)>,
    /// A reopen under way (design D4): requests queue in `after_main` until it resolves.
    opening_main: Option<Task<()>>,
    opening_panel: Option<PanelOpening>,
    /// What to do once the reopening window is open, in request order.
    after_main: Vec<MainRequest>,
    /// Fires [`RELEASE_AFTER`] after the panel was dismissed.
    release: Option<Task<()>>,
    /// Where the shortcut, tray and socket send their requests.
    signals: Sender<Signal>,
    /// The global shortcut, while the panel is enabled.
    hotkey: Option<Hotkey>,
    /// Why the last attempt to register the configured shortcut failed. The
    /// previous shortcut, if any, is still active.
    hotkey_error: Option<String>,
    /// The tray icon, while the panel is enabled.
    tray: Option<Tray>,
    /// The socket later instances forward `--quick` over, while enabled.
    listening: Option<instance::Listening>,
    /// The settings the app state follows.
    applied: Option<QuickPrefs>,
    _store: Subscription,
}

/// The host as a global, so the shortcut, tray and socket handlers reach it.
struct QuickGlobal(Entity<QuickHost>);

impl Global for QuickGlobal {}

impl QuickHost {
    /// Create the host and make it the app's. `main` is the window the app
    /// opened at startup, if any.
    pub(crate) fn install(
        store: Entity<AgentsStore>,
        main: Option<(AnyWindowHandle, Entity<QmtApp>)>,
        cx: &mut App,
    ) -> Entity<Self> {
        let (signals, requests) = async_channel::bounded(SIGNAL_QUEUE);
        let host = cx.new(|cx: &mut Context<Self>| {
            let observed = store.clone();
            Self {
                store,
                state: QuickState::default(),
                panel: None,
                main,
                opening_main: None,
                opening_panel: None,
                after_main: Vec::new(),
                release: None,
                signals,
                hotkey: None,
                hotkey_error: None,
                tray: None,
                listening: None,
                applied: None,
                _store: cx.observe(&observed, |host, _, cx| host.sync(cx)),
            }
        });
        cx.set_global(QuickGlobal(host.clone()));
        host.update(cx, |host, cx| {
            host.listen(requests, cx);
            host.sync(cx);
            // Links of a second launch arrive over the socket even with the
            // panel off (tests do not bind the user's real socket).
            #[cfg(not(test))]
            host.ensure_listening();
        });
        links::attach(host.read(cx).signals.clone());
        host
    }

    /// A `qmt://` link arrived: the main window comes forward (reopened when
    /// closed) and the store opens the Join dialog with it. The link is
    /// never logged beyond its scheme and path prefix.
    fn open_link(&mut self, link: &str, cx: &mut Context<Self>) {
        tracing::info!(link = %links::redacted(link), "invite link received");
        self.show_main(None, cx);
        let link = link.to_owned();
        self.store
            .update(cx, |store, cx| store.open_join(Some(link), cx));
    }

    /// Handle what arrives on the signal channel, one at a time.
    fn listen(&mut self, requests: Receiver<Signal>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Ok(signal) = requests.recv().await {
                if this
                    .update(cx, |host, cx| host.on_signal(signal, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn on_signal(&mut self, signal: Signal, cx: &mut Context<Self>) {
        match signal {
            Signal::TogglePanel => self.toggle(cx),
            Signal::OpenMain { activation_token } => self.show_main(activation_token, cx),
            Signal::Join(link) => self.open_link(&link, cx),
            Signal::Quit => cx.quit(),
            #[cfg(target_os = "linux")]
            Signal::PortalBound { shortcut, result } => {
                if let Some(hotkey) = &mut self.hotkey {
                    self.hotkey_error = result.as_ref().err().cloned();
                    hotkey.portal_bound(shortcut, result);
                    cx.notify();
                }
            }
            #[cfg(not(target_os = "linux"))]
            Signal::PortalBound { .. } => {}
        }
        // Taking this signal made room: links that found the queue full go
        // in behind the signals already queued, so they keep their order.
        links::refill();
    }

    /// Make the app match the quick panel settings: the shortcut and the
    /// quit mode follow `enabled`, and a changed shortcut is registered.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let wanted = self.store.read(cx).prefs().quick.clone();
        if self.applied.as_ref() == Some(&wanted) {
            return;
        }
        let was_enabled = self.applied.as_ref().is_some_and(|p| p.enabled);
        let shortcut_changed = self.applied.as_ref().map(|p| &p.shortcut) != Some(&wanted.shortcut);
        self.applied = Some(wanted.clone());
        if wanted.enabled {
            // The app lives on without windows: only Quit ends it.
            cx.set_quit_mode(QuitMode::Explicit);
            if self.hotkey.is_none() {
                self.hotkey = Some(Hotkey::start(self.signals.clone()));
            }
            if !was_enabled || shortcut_changed {
                self.register_shortcut(&wanted, cx);
            }
            if self.tray.is_none() {
                match Tray::new(self.signals.clone()) {
                    Ok(tray) => self.tray = Some(tray),
                    Err(error) => tracing::warn!(%error, "no tray icon"),
                }
            }
            self.ensure_listening();
        } else {
            cx.set_quit_mode(QuitMode::Default);
            self.hotkey = None;
            self.hotkey_error = None;
            self.tray = None;
            // The socket stays: `qmt://` links reach this instance over it
            // whether or not the panel is enabled.
        }
        cx.notify();
    }

    fn ensure_listening(&mut self) {
        if self.listening.is_none() {
            match instance::listen(&instance::Endpoint::for_user(), self.signals.clone()) {
                Ok(listening) => self.listening = Some(listening),
                Err(error) => tracing::warn!(%error, "not listening for `--quick`"),
            }
        }
    }

    /// Stop answering later instances and free their socket, before an update
    /// starts the new version (which must not hand its start over to this
    /// process). Returns once the socket is free.
    pub(crate) fn release_instance_socket(&mut self) {
        if let Some(listening) = self.listening.take() {
            listening.release();
        }
    }

    /// Listen again after a start that did not happen (the socket listens
    /// whether or not the panel is enabled: `qmt://` links arrive on it).
    pub(crate) fn restore_instance_socket(&mut self) {
        self.ensure_listening();
    }

    fn register_shortcut(&mut self, prefs: &QuickPrefs, cx: &mut Context<Self>) {
        let shortcut = if prefs.shortcut.is_empty() {
            hotkey::default_shortcut()
        } else {
            prefs.shortcut.as_str()
        };
        let Some(hotkey) = &mut self.hotkey else {
            return;
        };
        self.hotkey_error = hotkey.set(shortcut, cx).err();
        if let Some(error) = &self.hotkey_error {
            tracing::warn!(%error, shortcut, "quick panel shortcut not registered");
        }
    }

    /// How the shortcut stands, for Settings.
    pub(crate) fn hotkey_status(&self) -> HotkeyStatus {
        self.hotkey
            .as_ref()
            .map_or(HotkeyStatus::Off, Hotkey::status)
    }

    /// Why the configured shortcut could not be registered; the previous
    /// shortcut, shown by [`Self::hotkey_status`], is still active.
    pub(crate) fn hotkey_error(&self) -> Option<&str> {
        self.hotkey_error.as_deref()
    }

    /// Bring the main window forward, reopening it when it was closed.
    fn show_main(&mut self, activation_token: Option<String>, cx: &mut Context<Self>) {
        self.with_main(
            Box::new(move |_host, window, _, cx| {
                let _ = window.update(cx, |_, window, _| {
                    tray::activate_window(window, activation_token.clone())
                });
                cx.activate(true);
            }),
            cx,
        );
    }

    /// Run `request` against the main window: now when it is open, otherwise
    /// once the reopening it starts resolves (design D4). Requests keep their
    /// order while one opening is under way; a failed opening drops them.
    fn with_main(&mut self, request: MainRequest, cx: &mut Context<Self>) {
        if let Some((window, app)) = self.live_main(cx) {
            request(self, window, app, cx);
            return;
        }
        self.after_main.push(request);
        if self.opening_main.is_some() {
            return;
        }
        let store = self.store.clone();
        let this = cx.entity().downgrade();
        self.opening_main = Some(cx.spawn(async move |_, cx| {
            let opening = cx.update(|cx| crate::ui::open_main_window(&store, cx));
            let result = opening.await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |host, cx| host.main_opened(result, cx));
            }
        }));
    }

    /// The reopening resolved: run the queued requests in order on success,
    /// or warn and drop them on failure.
    fn main_opened(
        &mut self,
        result: Result<(AnyWindowHandle, Entity<QmtApp>)>,
        cx: &mut Context<Self>,
    ) {
        self.opening_main = None;
        let requests = std::mem::take(&mut self.after_main);
        match result {
            Ok(main) => {
                self.main = Some(main.clone());
                for request in requests {
                    request(self, main.0, main.1.clone(), cx);
                }
            }
            Err(error) => tracing::warn!(%error, "could not reopen the main window"),
        }
    }

    /// The installed host, if the quick panel is set up.
    pub(crate) fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<QuickGlobal>().map(|g| g.0.clone())
    }

    /// Show the panel when it is closed or opening, close it when it is open
    /// (an opening panel is cancelled, so a second press never stacks windows).
    pub(crate) fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.live_panel(cx).is_some()
            || self
                .opening_panel
                .as_ref()
                .is_some_and(PanelOpening::showing)
        {
            self.hide(cx);
        } else {
            self.show(cx);
        }
    }

    /// Open the panel (or bring the open one forward). The window opens
    /// asynchronously (design D5): while it does, `show` is a no-op and the
    /// session and draft are held by the opening, not by `state`.
    pub(crate) fn show(&mut self, cx: &mut Context<Self>) {
        if let Some((window, _)) = self.live_panel(cx) {
            let _ = window.update(cx, |_, window, _| window.activate_window());
            return;
        }
        let now = cx.background_executor().now();
        if let Some(opening) = &mut self.opening_panel {
            if opening.cancelled {
                self.release = None;
                if self.state.release_if_due(now) {
                    opening.expired = true;
                }
                if opening.expired {
                    // The window on its way holds the expired session and
                    // draft: let it close, then open a fresh one.
                    opening.reopen = true;
                } else {
                    // A cancelled opening is still on its way: take it back.
                    opening.cancelled = false;
                    opening.resume = self.state.resume(now);
                }
            }
            return;
        }
        self.release = None;
        let resume = self.state.resume(now);
        let display = self.main_display(cx);
        let store = self.store.clone();
        let opening = panel::open_window(store, resume.clone(), display, cx);
        let this = cx.entity().downgrade();
        let task = cx.spawn(async move |_, cx| {
            let result = opening.await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |host, cx| host.panel_opened(result, cx));
            }
        });
        self.opening_panel = Some(PanelOpening {
            _task: task,
            resume,
            cancelled: false,
            reopen: false,
            expired: false,
        });
    }

    /// The panel's opening resolved: take its keyboard focus on success;
    /// on failure warn and hand the session and draft back to the state.
    fn panel_opened(
        &mut self,
        result: Result<(AnyWindowHandle, Entity<QuickPanel>)>,
        cx: &mut Context<Self>,
    ) {
        let Some(opening) = self.opening_panel.take() else {
            return;
        };
        if opening.cancelled {
            // Hidden while opening: the session and draft are already back
            // in the state; close the window that still came up.
            match result {
                Ok((window, _)) => {
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                }
                Err(error) => tracing::warn!(%error, "could not open the quick panel"),
            }
            if opening.reopen {
                self.show(cx);
            }
            return;
        }
        match result {
            Ok((window, view)) => {
                // Take the keyboard focus, so that losing it later dismisses
                // the panel.
                let live = window
                    .update(cx, |_, window, _| window.activate_window())
                    .is_ok();
                if !live || view.read(cx).is_closed() {
                    // The window opened and closed again before the host was
                    // listening (focus moved away, or it was dismissed): its
                    // `Closed` went unheard, so take back what it would carry.
                    let kept = view.read(cx).kept(cx);
                    if live {
                        let _ = window.update(cx, |_, window, _| window.remove_window());
                    }
                    self.return_resume(kept, cx);
                    return;
                }
                let events = cx.subscribe(&view, Self::on_panel_event);
                self.panel = Some(OpenPanel {
                    window,
                    view,
                    _events: events,
                });
            }
            Err(error) => {
                tracing::warn!(%error, "could not open the quick panel");
                self.return_resume(opening.resume, cx);
            }
        }
    }

    /// Give a resume that no window took back to the state, keeping the
    /// release timer running for its session.
    fn return_resume(&mut self, resume: Resume, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        self.state.hide(resume.session, resume.draft, now);
        self.state.picks = resume.picks;
        self.arm_release(cx);
        cx.notify();
    }

    /// Close the panel, keeping its session and draft for the next opening.
    /// A panel still opening is cancelled instead.
    pub(crate) fn hide(&mut self, cx: &mut Context<Self>) {
        if let Some(opening) = &mut self.opening_panel {
            if opening.reopen {
                // Shown again after expiry, hidden again: no fresh opening.
                opening.reopen = false;
            } else if !opening.cancelled {
                opening.cancelled = true;
                let resume = opening.resume.clone();
                self.return_resume(resume, cx);
            }
            return;
        }
        let Some((window, view)) = self.live_panel(cx) else {
            return;
        };
        let _ = window.update(cx, |_, window, cx| {
            view.update(cx, |panel, cx| panel.dismiss(window, cx))
        });
    }

    /// The panel when its window is still open. A window that went away
    /// without the host hearing `Closed` is forgotten, and what it showed is
    /// kept as on a dismissal, so the next `show` opens a new one.
    fn live_panel(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(AnyWindowHandle, Entity<QuickPanel>)> {
        let open = self.panel.as_ref()?;
        let (window, view) = (open.window, open.view.clone());
        if window.update(cx, |_, _, _| ()).is_ok() {
            return Some((window, view));
        }
        self.panel = None;
        let kept = view.read(cx).kept(cx);
        self.return_resume(kept, cx);
        None
    }

    /// The display of the main window, to centre the panel on.
    fn main_display(&mut self, cx: &mut Context<Self>) -> Option<DisplayId> {
        let (window, _) = self.live_main(cx)?;
        window
            .update(cx, |_, window, cx| window.display(cx).map(|d| d.id()))
            .ok()
            .flatten()
    }

    /// The main window when it is still open.
    fn live_main(&mut self, cx: &mut Context<Self>) -> Option<(AnyWindowHandle, Entity<QmtApp>)> {
        let (window, app) = self.main.clone()?;
        if window.update(cx, |_, _, _| ()).is_ok() {
            Some((window, app))
        } else {
            self.main = None;
            None
        }
    }

    fn on_panel_event(
        &mut self,
        view: Entity<QuickPanel>,
        event: &QuickPanelEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            QuickPanelEvent::Closed {
                session,
                draft,
                picks,
            } => {
                self.panel = None;
                let now = cx.background_executor().now();
                self.state.hide(session.clone(), draft.clone(), now);
                self.state.picks = picks.clone();
                self.arm_release(cx);
                cx.notify();
            }
            QuickPanelEvent::OpenInMain { target, then } => {
                let from = HandoffFrom::of(&view, cx);
                self.open_in_main(target.clone(), then.clone(), Some(from), cx);
            }
        }
    }

    /// Show `target` in the main window (reopening it when closed), bring it
    /// to the front and close the panel (design D7). `then` is an app-level
    /// request of the panel's pane (a fork, an undo) the main window takes up.
    /// `from` is the panel that asked: only that panel is closed, and only
    /// while it shows what it asked with, so a panel opened or worked in
    /// while the main window was reopening is left as it is.
    pub(crate) fn open_in_main(
        &mut self,
        target: SessionRef,
        then: Option<SessionPaneEvent>,
        from: Option<HandoffFrom>,
        cx: &mut Context<Self>,
    ) {
        self.with_main(
            Box::new(move |host, window, app, cx| {
                app.update(cx, |app, cx| app.show_session(target.clone(), cx));
                if let Some(event) = then.clone() {
                    let _ = window.update(cx, |_, window, cx| {
                        app.update(cx, |app, cx| {
                            app.apply_pane_event(event.clone(), window, cx)
                        })
                    });
                }
                let _ = window.update(cx, |_, window, _| window.activate_window());
                cx.activate(true);
                if let Some(open) = &host.panel
                    && from
                        .as_ref()
                        .is_some_and(|from| from.matches(&open.view, cx))
                {
                    let view = open.view.clone();
                    let _ = open.window.update(cx, |_, window, cx| {
                        view.update(cx, |panel, cx| panel.close_handed_off(window, cx))
                    });
                }
            }),
            cx,
        );
    }

    /// Release the session once the panel has stayed closed long enough.
    fn arm_release(&mut self, cx: &mut Context<Self>) {
        self.release = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RELEASE_AFTER).await;
            let _ = this.update(cx, |host, cx| {
                let now = cx.background_executor().now();
                if host.state.release_if_due(now) {
                    // A cancelled opening still on its way holds what was
                    // just released: it must not be taken back.
                    if let Some(opening) = &mut host.opening_panel
                        && opening.cancelled
                    {
                        opening.expired = true;
                    }
                    cx.notify();
                }
            });
        }));
    }

    /// Stand in for the platform's shortcut backend.
    #[cfg(test)]
    pub(crate) fn set_hotkey_for_test(&mut self, hotkey: Hotkey) {
        self.hotkey = Some(hotkey);
    }

    /// Start the next panel window on `session`, as one closed with it shown.
    #[cfg(test)]
    pub(crate) fn resume_session_for_test(&mut self, session: Entity<OpenSession>) {
        self.state.session = Some(session);
    }

    #[cfg(test)]
    pub(crate) fn state(&self) -> &QuickState {
        &self.state
    }

    /// The main window the host knows.
    #[cfg(test)]
    pub(crate) fn main_for_test(&self) -> Option<AnyWindowHandle> {
        self.main.as_ref().map(|(window, _)| *window)
    }

    /// The main app the host knows.
    #[cfg(test)]
    pub(crate) fn main_app_for_test(&self) -> Option<Entity<QmtApp>> {
        self.main.as_ref().map(|(_, app)| app.clone())
    }

    /// The open panel window and view.
    #[cfg(test)]
    pub(crate) fn panel_for_test(&self) -> Option<(AnyWindowHandle, Entity<QuickPanel>)> {
        self.panel.as_ref().map(|p| (p.window, p.view.clone()))
    }
}

#[cfg(test)]
mod tests;
