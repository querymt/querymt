//! `SessionPane`: one session shown in a surface (design D6). It owns what the
//! surface remembers about that session: the strong handle that keeps it
//! open, the back stack of delegated sessions, the transcript list and the
//! composer. Two panes that show the same session share its
//! [`OpenSession`](crate::session::open::OpenSession) and nothing else.
//!
//! What belongs to the app (dialogs, the image viewer, other pages) leaves as
//! a [`SessionPaneEvent`].

use std::collections::{HashMap, HashSet};

use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::inbox::RequestCards;
use super::inbox::RequestCardsEvent;
use super::preview::{PreviewImage, chat_gallery};
use super::session_view::{Density, Transcript};
use super::smooth_scroll::SmoothScroll;
use super::start::AttachmentHost;
use super::turn_diff::TurnDiff;
use super::{Page, QmtApp, kit};
use crate::session::SessionView;
use crate::session::open::{OpenSession, ReconnectOrigin, SessionKey, SessionRef};
use crate::store::drafts::Draft;
use crate::store::worktree::WorktreeAction;
use crate::store::{AgentsStore, Attachment, StoreEvent};
use crate::theme::Palette;
use crate::usage::TokenKey;

/// What a pane asks of the surface that hosts it.
#[derive(Clone)]
pub(crate) enum SessionPaneEvent {
    /// Back with nothing left on the back stack: show the session list.
    Leave,
    /// Ask before forking turn `turn` at `message_id`. Identities, not row
    /// positions: the request may be taken up after the transcript changed
    /// (a quick panel hand-off waiting for the main window).
    Fork { turn: String, message_id: String },
    /// Show tool call `0`'s image in the lightbox: the window that owns the
    /// lightbox fetches the original, so its arrival reaches that lightbox
    /// (a quick panel hands the request to the main window and closes).
    OpenToolImage(String),
    /// Show images in the lightbox.
    OpenImage {
        images: Vec<PreviewImage>,
        index: usize,
    },
    /// The original of tool call `tool_call`'s image arrived: it replaces
    /// the preview the lightbox shows once decoded. `None`: it could not be
    /// loaded, the preview stays.
    ReplaceImage {
        tool_call: String,
        image: Option<std::sync::Arc<Image>>,
    },
    /// Ask before rolling the workspace back to this user message.
    ConfirmUndo(String),
    /// Open the worktree dialog for the session.
    Worktree(WorktreeAction),
    /// Open the debug events of a session.
    DebugEvents { agent: String, session: String },
    /// Open the delegate routing dialog.
    Delegates,
    /// Open the model picker.
    ModelPicker,
    /// Start a session in `cwd` on `agent`.
    NewSessionIn { cwd: String, agent: String },
    /// Open the connector settings.
    ConnectorSettings,
    /// Continue the session in the main window (the quick panel's pane).
    OpenInMain,
}

/// The composer: its input and size, attachments, the slash command list, why a command was not sent and the connector sign-in code.
pub(super) struct ComposerState {
    /// Lines the empty composer is tall (see `set_composer_bar`).
    rest_lines: usize,
    /// Lines the composer grows to before it scrolls (see `set_composer_bar`).
    max_lines: usize,
    pub(super) prompt: Entity<TextareaState>,
    pub(super) attachments: Vec<Attachment>,
    pub(super) attach_error: Option<String>,
    pub(super) options_open: bool,
    /// The toolbar has room for "Waiting for you" on the MCP servers button.
    pub(super) waiting_words: bool,
    /// Callback / code input of the connector sign-in shown above the composer.
    pub(super) oauth_code: Entity<InputState>,
    /// Highlighted row of the composer's slash command list.
    pub(super) slash_cursor: usize,
    /// Composer text at which Esc closed the slash command list; the list
    /// stays closed until the text changes.
    pub(super) slash_dismissed: Option<String>,
    /// The draft the input and the attachments show: its session (`None`:
    /// the chat not started yet) and its edit (see `session_view/drafts.rs`).
    pub(super) shown_draft: (Option<SessionKey>, u64),
    /// The draft of the chat not started yet, while a session is shown.
    pub(super) next_chat: Draft,
    /// Comment inputs of the pending quotes shown, by quote id.
    pub(super) quote_comments: HashMap<u64, super::session_view::QuoteComment>,
    pub(super) slash_scroll: ScrollHandle,
    /// Why the command the user last sent from the composer was not sent;
    /// shown in the hint row until the text changes.
    pub(super) blocked: Option<Blocked>,
}

impl ComposerState {
    /// The text changed: a new query starts at the best match of the slash
    /// command list, a dismissal (Esc) ends with the first edit, and a
    /// command that was refused is no longer the thing to explain.
    pub(super) fn on_edit(&mut self) {
        self.slash_cursor = 0;
        self.slash_dismissed = None;
        self.blocked = None;
    }

    /// An empty composer resting at `rest_lines` and growing to `max_lines`.
    fn new(rest_lines: usize, max_lines: usize, window: &mut Window, cx: &mut App) -> Self {
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(rest_lines, max_lines)
                .placeholder("Reply to the agent…")
        });
        let oauth_code =
            cx.new(|cx| InputState::new(window, cx).placeholder("Callback URL or code"));
        Self {
            rest_lines,
            max_lines,
            prompt,
            attachments: Vec::new(),
            attach_error: None,
            options_open: false,
            waiting_words: false,
            oauth_code,
            slash_cursor: 0,
            slash_dismissed: None,
            shown_draft: (None, 0),
            next_chat: Draft::default(),
            quote_comments: HashMap::new(),
            slash_scroll: ScrollHandle::new(),
            blocked: None,
        }
    }
}

/// The header chrome: which popovers and panels are open and the usage ring's pin.
#[derive(Default)]
pub(super) struct ChromeState {
    pub(super) details_open: bool,
    pub(super) menu_open: bool,
    pub(super) plan_open: bool,
    pub(super) waiting_open: bool,
    /// The list of pending quotes is open (one dock list at a time).
    pub(super) quotes_open: bool,
    pub(super) usage_totals: bool,
    pub(super) usage_pinned: Option<TokenKey>,
    pub(super) usage_hovered: Option<TokenKey>,
}

impl ChromeState {
    /// Close the popover that is open (the quotes list, the waiting list, the
    /// details panel or the actions menu, in that order); true when one was.
    pub(super) fn close_popover(&mut self) -> bool {
        std::mem::take(&mut self.quotes_open)
            || std::mem::take(&mut self.waiting_open)
            || std::mem::take(&mut self.details_open)
            || std::mem::take(&mut self.menu_open)
    }

    /// Close the details panel and the actions menu. The plan and the waiting
    /// list stay as the user left them.
    pub(super) fn close_all(&mut self) {
        self.details_open = false;
        self.menu_open = false;
    }
}

/// What the transcript rows hold: expanded rows, the copied marker, the find bar, the turn changes panel and the viewers of the expanded edit cards.
#[derive(Default)]
pub(super) struct ItemsState {
    /// The find bar over the transcript, while it is open.
    pub(super) find: Option<super::find::FindBar>,
    pub(super) copied: Option<String>,
    pub(super) expanded: HashSet<String>,
    pub(super) turn_diff: TurnDiff,
    /// Viewers of the expanded edit cards, by tool call id: created when a
    /// card expands, dropped when it collapses or the session changes.
    pub(super) diff_cards: std::collections::HashMap<String, super::diff_view::DiffView>,
    /// Session `diff_cards` belongs to.
    pub(super) diff_cards_session: String,
}

impl ItemsState {
    /// The edit card viewers belong to the session they were built for: a
    /// different one starts with none.
    pub(super) fn retain_for_session(&mut self, session_key: String) {
        if self.diff_cards_session != session_key {
            self.diff_cards_session = session_key;
            self.diff_cards.clear();
        }
    }
}

pub(crate) struct SessionPane {
    pub(super) store: Entity<AgentsStore>,
    /// How much the pane shows: the main window is comfortable, the quick
    /// panel compact. Fixed for the pane's life.
    pub(super) density: Density,
    /// The pane sits on a translucent material (the quick panel on a desktop
    /// that has one): it paints no veil of its own over the transcript.
    pub(super) glass: bool,
    /// Colours of this pane in place of the app's, for a host with a look of
    /// its own (the quick panel's HUD). `None` uses the global palette.
    palette: Option<Palette>,
    /// The composer: its input and size, attachments, the slash command list, why a command was not sent and the connector sign-in code.
    pub(super) composer: ComposerState,
    /// The session shown. The strong handle is what keeps it open.
    pub(super) session: Option<Entity<OpenSession>>,
    /// Delegated sessions left to return to, nearest last.
    pub(super) back: Vec<SessionRef>,
    pub(super) transcript: Transcript,
    /// What the transcript rows hold: expanded rows, the copied marker, the find bar, the turn changes panel and the viewers of the expanded edit cards.
    pub(super) items: ItemsState,
    /// The header chrome: which popovers and panels are open and the usage ring's pin.
    pub(super) chrome: ChromeState,
    pub(super) smooth_scroll: SmoothScroll,
    pub(super) dismissed: kit::Dismissed,
    pub(super) cards: Entity<RequestCards>,
    /// Width the host keeps beside the pane (the sidebar), for the turn diff.
    pub(super) reserved_w: Pixels,
    _session: Option<Subscription>,
    _subs: Vec<Subscription>,
}

/// Why the open session cannot take a prompt or command now
/// (slash-command-actions D3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Blocked {
    NotConnected,
    /// A read-only session lists no commands, so this is never shown for one.
    ReadOnly,
    Loading,
    LoadFailed,
    TurnRunning,
}

impl Blocked {
    /// The copy shown to the user.
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Blocked::NotConnected => "Agent not connected",
            Blocked::ReadOnly => "Session is read-only",
            Blocked::Loading => "Session is loading",
            Blocked::LoadFailed => "Session could not be loaded",
            Blocked::TurnRunning => "Available when the turn ends",
        }
    }
}

impl EventEmitter<SessionPaneEvent> for SessionPane {}

impl SessionPane {
    pub(super) fn new(
        store: Entity<AgentsStore>,
        smooth_scroll: SmoothScroll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_density(store, smooth_scroll, Density::Comfortable, window, cx)
    }

    /// A pane at `density` (the quick panel passes [`Density::Compact`]).
    pub(crate) fn with_density(
        store: Entity<AgentsStore>,
        smooth_scroll: SmoothScroll,
        density: Density,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (min_lines, max_lines) = density.composer_lines();
        let composer = ComposerState::new(min_lines, max_lines, window, cx);
        let cards = cx.new(|cx| RequestCards::new(store.clone(), cx));
        let subs = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.observe(&cards, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &composer.prompt,
                window,
                |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.composer.on_edit();
                        this.keep_text(cx);
                        cx.notify();
                    }
                },
            ),
            cx.subscribe(&store, |this, _, event: &StoreEvent, cx| {
                this.on_store_event(event, cx)
            }),
            // A detached remote session tries to reconnect, quietly, when
            // its window becomes active; the session decides whether it may.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active()
                    && let Some(session) = &this.session
                {
                    session.update(cx, |open, cx| {
                        open.reconnect(ReconnectOrigin::Automatic, cx)
                    });
                }
            }),
        ];
        Self {
            store,
            density,
            glass: false,
            palette: None,
            composer,
            session: None,
            back: Vec::new(),
            transcript: Transcript::new(),
            items: ItemsState::default(),
            chrome: ChromeState::default(),
            smooth_scroll,
            dismissed: kit::Dismissed::default(),
            cards,
            reserved_w: px(0.),
            _session: None,
            _subs: subs,
        }
    }

    /// The session shown, if any.
    pub(crate) fn session(&self) -> Option<&Entity<OpenSession>> {
        self.session.as_ref()
    }

    /// There is a delegating session to return to.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    /// The composer's input, for hosts that draw it themselves.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn prompt_input(&self) -> &Entity<TextareaState> {
        &self.composer.prompt
    }

    /// The files attached to the draft.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn attached(&self) -> Vec<Attachment> {
        self.composer.attachments.clone()
    }

    /// Text in the composer.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn draft(&self, cx: &App) -> String {
        self.composer.prompt.read(cx).value().to_string()
    }

    /// Replace the composer's text.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn set_draft(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_draft(window, cx);
        let text = SharedString::from(text.to_owned());
        self.composer
            .prompt
            .update(cx, |input, cx| input.set_value(text, window, cx));
        self.keep_text(cx);
    }

    /// Height of the transcript's viewport and how much taller than it the
    /// content is (0 when it fits), as of the last layout. The quick panel
    /// grows by the overflow (design D13).
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn content_metrics(&self) -> (f32, f32) {
        let list = &self.transcript.list;
        (
            f32::from(list.viewport_bounds().size.height),
            f32::from(list.max_offset_for_scrollbar().y).max(0.),
        )
    }

    /// Scroll the transcript to `item_ix`, with no following of the tail, so
    /// a test can tell that the position was kept.
    #[cfg(test)]
    pub(crate) fn scroll_to_item_for_test(&mut self, item_ix: usize) {
        let list = &self.transcript.list;
        list.set_follow_mode(gpui_kit::FollowMode::Normal);
        list.scroll_to(gpui_kit::ListOffset {
            item_ix,
            offset_in_item: gpui_kit::px(0.),
        });
    }

    /// The composer has the keyboard focus.
    #[cfg(test)]
    pub(crate) fn composer_focused_for_test(&self, window: &Window, cx: &App) -> bool {
        gpui_kit::Focusable::focus_handle(&self.composer.prompt, cx).is_focused(window)
    }

    /// Where the transcript is scrolled to.
    #[cfg(test)]
    pub(crate) fn scroll_top_for_test(&self) -> gpui_kit::ListOffset {
        self.transcript.list.logical_scroll_top()
    }

    /// The pane sits on a translucent material.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn set_glass(&mut self, glass: bool, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.glass, glass) != glass {
            cx.notify();
        }
    }

    /// Paint the pane, its markdown and its diffs with `palette` instead of
    /// the app's; `None` goes back to the app's.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn set_palette(&mut self, palette: Option<Palette>, cx: &mut Context<Self>) {
        if self.palette != palette {
            self.palette = palette;
            // Rows are cached by signature; the colours are part of it.
            cx.notify();
        }
    }

    /// A host that shows the composer's input alone, as a bar, asks for one
    /// line at rest (`bar`); otherwise it rests at the density's lines. A bar
    /// grows to `bar_max_lines`, which the host sizes to the room it has (a
    /// long prompt must not stop at the density's limit while the window
    /// could still grow); otherwise the composer grows to the density's limit.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn set_composer_bar(
        &mut self,
        bar: bool,
        bar_max_lines: usize,
        cx: &mut Context<Self>,
    ) {
        let (rest, max) = if bar {
            (1, bar_max_lines.max(1))
        } else {
            self.density.composer_lines()
        };
        if (self.composer.rest_lines, self.composer.max_lines) != (rest, max) {
            self.composer.rest_lines = rest;
            self.composer.max_lines = max;
            self.composer
                .prompt
                .update(cx, |input, cx| input.set_auto_grow(rest, max, cx));
        }
    }

    /// Lines the composer grows to before it scrolls.
    #[cfg(test)]
    pub(crate) fn max_lines_for_test(&self) -> usize {
        self.composer.max_lines
    }

    /// The colours the pane paints with: its own, else the app's.
    pub(super) fn palette(&self, cx: &App) -> Palette {
        self.palette.unwrap_or_else(|| *crate::theme::palette(cx))
    }

    /// The colours the pane paints with.
    #[cfg(test)]
    pub(crate) fn palette_for_test(&self, cx: &App) -> Palette {
        self.palette(cx)
    }

    /// Put the keyboard focus in the composer.
    pub(crate) fn focus_composer(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer
            .prompt
            .update(cx, |input, cx| input.focus(window, cx));
    }

    /// The composer is shown: a new chat, or a session that takes input. A
    /// read-only session (archived, handed off) has none to focus.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn takes_input(&self, cx: &App) -> bool {
        self.view(cx).is_none_or(|v| v.access.is_none())
    }

    /// Hand focus back to the composer after one of the pane's popovers
    /// closes, when the shown session takes input (not read-only).
    pub(super) fn restore_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view(cx).is_some_and(|v| v.access.is_none()) {
            self.focus_composer(window, cx);
        }
    }

    /// The transcript state of the session shown.
    pub(crate) fn view<'a>(&'a self, cx: &'a App) -> Option<&'a SessionView> {
        self.session.as_ref().map(|session| &session.read(cx).view)
    }

    /// Key of the session shown.
    pub(crate) fn key(&self, cx: &App) -> Option<SessionKey> {
        self.session
            .as_ref()
            .map(|session| session.read(cx).key.clone())
    }

    /// Show `session`, keeping the back stack.
    pub(crate) fn show(&mut self, session: Entity<OpenSession>, cx: &mut Context<Self>) {
        self.close_panels();
        self.close_find(cx);
        self._session = Some(cx.observe(&session, |this, _, cx| {
            this.sync_find(cx);
            cx.notify()
        }));
        self.session = Some(session);
        cx.notify();
    }

    /// Show nothing; the session closes when no other surface holds it.
    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        self.close_panels();
        self.close_find(cx);
        self._session = None;
        self.session = None;
        self.back.clear();
        cx.notify();
    }

    /// Show the session `target` as a fresh start: the back stack is dropped.
    pub(crate) fn open(&mut self, target: SessionRef, cx: &mut Context<Self>) {
        let session = self.store.update(cx, |s, cx| s.open(target, cx));
        self.back.clear();
        self.show(session, cx);
    }

    /// Open delegated session `child` of the session shown; Back returns to
    /// the current one. The child may run in a folder of its own: the one the
    /// agent told, by its list or its subagent update. Else a QueryMT agent
    /// gets none, opens the session where it runs and says where; for other
    /// agents an unset folder is the parent's (ACP).
    pub(super) fn open_child(&mut self, agent: &str, child: &str, cx: &mut Context<Self>) {
        let Some(current) = self.current_ref(cx) else {
            return;
        };
        let store = self.store.read(cx);
        let summary = store.session_summary(agent, child);
        let title = summary.map(|s| s.title.clone()).unwrap_or_default();
        let querymt = store
            .runtime(agent)
            .is_some_and(|rt| rt.connection.capabilities.is_some());
        let cwd = summary
            .map(|s| s.cwd.clone())
            .filter(|cwd| !cwd.is_empty())
            .or_else(|| self.view(cx)?.subagent_cwd(child))
            .unwrap_or_else(|| {
                if querymt {
                    String::new()
                } else {
                    current.cwd.clone()
                }
            });
        let target = SessionRef {
            key: SessionKey::new(agent, child),
            cwd,
            title,
        };
        self.follow_reference(current, target, cx);
    }

    pub(super) fn open_reference(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(current) = self.current_ref(cx) else {
            return;
        };
        let Some(summary) = self
            .store
            .read(cx)
            .session_reference(current.key.agent.as_str(), id)
        else {
            return;
        };
        let target = SessionRef {
            key: SessionKey::new(&summary.agent_id, &summary.id),
            cwd: summary.cwd.clone(),
            title: summary.display_title(),
        };
        self.follow_reference(current, target, cx);
    }

    fn follow_reference(
        &mut self,
        current: SessionRef,
        target: SessionRef,
        cx: &mut Context<Self>,
    ) {
        if target.key != current.key {
            let session = self.store.update(cx, |s, cx| s.open(target, cx));
            self.back.push(current);
            self.show(session, cx);
        }
    }

    /// Back: to the session this one was opened from, else out of the pane
    /// (the host decides where).
    pub(crate) fn go_back(&mut self, cx: &mut Context<Self>) {
        let Some(mut parent) = self.back.pop() else {
            cx.emit(SessionPaneEvent::Leave);
            return;
        };
        // Prefer the list's current title; the stored one may be stale.
        if let Some(title) = self
            .store
            .read(cx)
            .session_summary(parent.key.agent.as_str(), parent.key.session.as_str())
            .map(|s| s.title.clone())
            .filter(|t| !t.trim().is_empty())
        {
            parent.title = title;
        }
        let session = self.store.update(cx, |s, cx| s.open(parent, cx));
        self.show(session, cx);
    }

    /// What it takes to open the session shown again.
    pub(crate) fn current_ref(&self, cx: &App) -> Option<SessionRef> {
        let session = self.session.as_ref()?.read(cx);
        Some(SessionRef {
            key: session.key.clone(),
            cwd: session.view.cwd.clone(),
            title: session.view.title.clone(),
        })
    }

    /// The pane shows a session another surface also holds: reload it.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session.update(cx, |o, cx| o.reload(cx));
        }
    }

    /// Close the popover of the pane that is open; true when one was.
    pub(crate) fn close_popover(&mut self) -> bool {
        std::mem::take(&mut self.composer.options_open) || self.chrome.close_popover()
    }

    /// Popovers belong to the session that opened them.
    pub(super) fn close_panels(&mut self) {
        self.composer.options_open = false;
        self.chrome.close_all();
    }

    fn on_store_event(&mut self, event: &StoreEvent, cx: &mut Context<Self>) {
        let here = self.key(cx);
        match event {
            StoreEvent::Spawned { from, child } if here.as_ref() == Some(from) => {
                self.open(child.clone(), cx)
            }
            StoreEvent::Deleted(key) => {
                self.back.retain(|r| &r.key != key);
                if here.as_ref() == Some(key) {
                    self.clear(cx);
                }
            }
            StoreEvent::Spawned { .. } => {}
        }
    }

    // ---- what the session's controls do -------------------------------------

    /// Fetch the turns preceding the loaded transcript.
    pub(super) fn load_older(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session.update(cx, |o, cx| o.load_older(cx));
        }
    }

    /// Clear a failed older-history fetch and try again.
    pub(super) fn retry_older(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session.update(cx, |o, cx| o.retry_older(cx));
        }
    }

    /// Fetch the complete `part` of tool call `id`, which a windowed load shortened.
    pub(super) fn load_tool_content(
        &mut self,
        id: &str,
        part: &'static str,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = &self.session {
            session.update(cx, |o, cx| o.load_tool_content(id, part, cx));
        }
    }

    /// `session/cancel` for the running turn.
    pub(super) fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session.update(cx, |o, cx| o.cancel(cx));
        }
    }

    /// Send the failed prompt `client_prompt_id` again.
    pub(super) fn retry_failed(&mut self, client_prompt_id: &str, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session.update(cx, |o, cx| o.retry_failed(client_prompt_id, cx));
        }
    }

    /// Hide the card of the failed prompt `client_prompt_id`.
    pub(super) fn dismiss_failure(&mut self, client_prompt_id: &str, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session.update(cx, |o, cx| o.dismiss_failure(client_prompt_id, cx));
        }
    }

    /// Remove a queued message before it starts.
    pub(super) fn discard_queued(&mut self, input_id: &str, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session.update(cx, |o, cx| o.discard_queued(input_id, cx));
        }
    }

    /// Revert the workspace to before the user turn `message_id`.
    pub(super) fn undo_to(&mut self, message_id: String, cx: &mut Context<Self>) {
        if let Some(session) = self.session.clone() {
            self.store
                .update(cx, |s, cx| s.undo_workspace_to(&session, message_id, cx));
        }
    }

    /// Re-apply the most recently undone turn.
    pub(super) fn redo(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.session.clone() {
            self.store
                .update(cx, |s, cx| s.redo_workspace(&session, cx));
        }
    }

    /// Change a config option of the session.
    pub(super) fn set_option(&mut self, config_id: &str, value: &str, cx: &mut Context<Self>) {
        if let Some(session) = self.session.clone() {
            self.store.update(cx, |s, cx| {
                s.set_session_option(&session, config_id, value, cx)
            });
        }
    }

    /// Why the effort has no effect with the session's model ([`AgentsStore::effort_unused`]).
    fn effort_unused(&self, cx: &App) -> Option<String> {
        let store = self.store.read(cx);
        let view = self.view(cx)?;
        store.effort_unused(&view.agent_id, store.session_model(view)?)
    }

    /// Switch the session shown to its next reasoning effort (Cmd/Ctrl+T).
    /// Nothing happens while the agent offers none, a change is still pending
    /// or the model does not use it.
    pub(crate) fn cycle_reasoning(&mut self, cx: &mut Context<Self>) {
        if self.effort_unused(cx).is_some() {
            return;
        }
        let Some(option) = self.view(cx).and_then(|v| {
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
        self.set_option(&option.id, &value, cx);
    }

    /// Ask the window that owns the lightbox to show the image tool call
    /// `id` returned ([`SessionPaneEvent::OpenToolImage`]).
    pub(crate) fn open_tool_image(&mut self, id: &str, cx: &mut Context<Self>) {
        cx.emit(SessionPaneEvent::OpenToolImage(id.to_owned()));
    }

    /// Show the image tool call `id` returned: its preview at once, then the
    /// original (`querymt/session/toolImage`) in its place. A call without a
    /// preview (a session from before previews) opens when the original
    /// arrives.
    pub(super) fn show_tool_image(&mut self, id: &str, cx: &mut Context<Self>) {
        use crate::session::ContentFetch;
        let Some(session) = self.session.clone() else {
            return;
        };
        let Some(call) = self.view(cx).and_then(|view| view.truncated_tool(id)) else {
            return;
        };
        let summary = call.summary();
        let name = summary
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&summary)
            .to_owned();
        let preview = call.image.clone();
        let in_flight = matches!(call.fetch, Some(ContentFetch::Loading(_)));
        let request = if in_flight {
            None
        } else {
            session.update(cx, |o, cx| o.request_tool_image(id, cx))
        };
        // The preview at once, laid out at the original's size, loading until
        // the original replaces it.
        if let Some(preview) = &preview {
            let mut shown = PreviewImage::new(name.clone(), preview.preview.clone());
            shown.tool_call = Some(id.to_owned());
            shown.size = preview.original.map(|(w, h, _)| (w, h));
            shown.loading = in_flight || request.is_some();
            cx.emit(SessionPaneEvent::OpenImage {
                images: vec![shown],
                index: 0,
            });
        }
        let Some(request) = request else {
            return;
        };
        let id = id.to_owned();
        let opened = preview.is_some();
        cx.spawn(async move |this, cx| {
            let image = match request.await {
                Ok(reply) => {
                    cx.background_executor()
                        .spawn(async move { decode_tool_image(&reply) })
                        .await
                }
                Err(error) => Err(error),
            };
            session.update(cx, |o, cx| {
                let failed = image.as_ref().err().map(|error| {
                    tracing::warn!(%error, tool = %id, "tool image fetch failed");
                    ContentFetch::Failed(format!("Could not load the original image: {error}"))
                });
                o.view.set_tool_fetch(&id, failed);
                cx.notify();
            });
            let _ = this.update(cx, |_, cx| match image {
                // The lightbox shows the preview: the original replaces it,
                // or, on failure, the preview stays without the spinner.
                _ if opened => cx.emit(SessionPaneEvent::ReplaceImage {
                    tool_call: id.clone(),
                    image: image.ok(),
                }),
                Ok(image) => {
                    let mut shown = PreviewImage::new(name, image);
                    shown.tool_call = Some(id.clone());
                    cx.emit(SessionPaneEvent::OpenImage {
                        images: vec![shown],
                        index: 0,
                    });
                }
                Err(_) => {}
            });
        })
        .detach();
    }

    /// Open attachment `ix` of transcript item `key` in the lightbox.
    pub(super) fn open_chat_image(&mut self, key: &str, ix: usize, cx: &mut Context<Self>) {
        let Some(view) = self.view(cx) else {
            return;
        };
        let (images, index) = chat_gallery(view, key, ix);
        if !images.is_empty() {
            cx.emit(SessionPaneEvent::OpenImage { images, index });
        }
    }
}

/// The image of a `querymt/session/toolImage` reply.
fn decode_tool_image(reply: &serde_json::Value) -> Result<std::sync::Arc<Image>, String> {
    use base64::Engine as _;
    let field = |key: &str| reply.get(key).and_then(serde_json::Value::as_str);
    let mime = field("mimeType").ok_or("the agent returned no image")?;
    let format = ImageFormat::from_mime_type(mime)
        .ok_or_else(|| format!("unsupported image type {mime}"))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(field("data").ok_or("the agent returned no image")?)
        .map_err(|e| format!("invalid image data: {e}"))?;
    Ok(std::sync::Arc::new(Image::from_bytes(format, bytes)))
}

impl AttachmentHost for SessionPane {
    fn attachments(&self) -> &[Attachment] {
        &self.composer.attachments
    }

    fn shown_draft(&self) -> Option<SessionKey> {
        self.composer.shown_draft.0.clone()
    }

    fn edit_attachments(
        &mut self,
        session: Option<&SessionKey>,
        edit: impl FnOnce(&mut Vec<Attachment>),
        cx: &mut Context<Self>,
    ) {
        let Some(key) = session else {
            return edit(match self.composer.shown_draft {
                (None, _) => &mut self.composer.attachments,
                _ => &mut self.composer.next_chat.attachments,
            });
        };
        let store = self.store.clone();
        if store.read(cx).draft_deleted(key) {
            return;
        }
        let before = store.read(cx).draft(key).map_or(0, |draft| draft.edit);
        let change = |draft: &mut Draft| edit(&mut draft.attachments);
        let now = store.update(cx, |s, cx| s.edit_draft(key, change, cx));
        // A draft that changed elsewhere since is left to `sync_draft`.
        if self.composer.shown_draft == (Some(key.clone()), before) {
            self.composer.shown_draft.1 = now;
            let files = store.read(cx).draft(key).map(|d| d.attachments.clone());
            self.composer.attachments = files.unwrap_or_default();
        }
    }

    fn set_attach_error(&mut self, error: Option<String>) {
        self.composer.attach_error = error;
    }

    fn open_attachment_image(&mut self, id: &str, _: &mut Window, cx: &mut Context<Self>) {
        let (images, index) = super::preview::composer_gallery(&self.composer.attachments, id);
        if !images.is_empty() {
            cx.emit(SessionPaneEvent::OpenImage { images, index });
        }
    }
}

impl super::mcp_composer::McpHost for SessionPane {
    fn mcp_store(&self) -> &Entity<AgentsStore> {
        &self.store
    }

    fn mcp_target(&self, cx: &App) -> Option<super::mcp_composer::McpTarget> {
        self.key(cx).map(super::mcp_composer::McpTarget::Session)
    }
}

impl QmtApp {
    /// The session the main window shows, read.
    pub(crate) fn main_view<'a>(&'a self, cx: &'a App) -> Option<&'a SessionView> {
        self.pane.read(cx).view(cx)
    }

    /// The session entity the main window shows.
    #[cfg(test)]
    pub(crate) fn main_session_for_test(
        &self,
        cx: &App,
    ) -> Option<Entity<crate::session::open::OpenSession>> {
        self.pane.read(cx).session().cloned()
    }

    /// The text in the main window's composer.
    #[cfg(test)]
    pub(crate) fn main_draft_for_test(&self, cx: &App) -> String {
        self.pane.read(cx).draft(cx)
    }

    /// Key of the session the main window shows.
    pub(crate) fn main_key(&self, cx: &App) -> Option<SessionKey> {
        self.pane.read(cx).key(cx)
    }

    /// Show `target` in the main window's pane.
    pub(super) fn open_ref(&mut self, target: SessionRef, cx: &mut Context<Self>) {
        // A session still waiting from a link or history travel must not
        // replace this one when it is listed later.
        self.abandon_pending_open();
        // A confirmation asked from another session is not for this one
        // (a fork being created finishes on its own).
        if self.main_key(cx).as_ref() != Some(&target.key) {
            self.confirm_undo = None;
            if self.fork.as_ref().is_some_and(|d| !d.pending) {
                self.fork = None;
            }
        }
        self.pane.update(cx, |pane, cx| pane.open(target, cx));
        self.page = Page::Session;
        cx.notify();
    }

    /// Show `target` in the main window's pane, as the quick panel's "open in
    /// main window" does. The session is the one the panel holds, so it is
    /// not loaded again.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn show_session(&mut self, target: SessionRef, cx: &mut Context<Self>) {
        self.open_ref(target, cx);
    }

    /// Do what the main window does when its pane asks for `event`; the quick
    /// panel hands such requests over after showing its session here.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn apply_pane_event(
        &mut self,
        event: SessionPaneEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.pane.clone();
        self.on_pane_event(&pane, &event, window, cx);
    }

    pub(super) fn open_session(
        &mut self,
        agent: &str,
        session_id: &str,
        cwd: &str,
        title: &str,
        cx: &mut Context<Self>,
    ) {
        self.open_ref(
            SessionRef {
                key: SessionKey::new(agent, session_id),
                cwd: cwd.to_owned(),
                title: title.to_owned(),
            },
            cx,
        );
    }

    pub(super) fn open_summary(
        &mut self,
        s: &crate::store::SessionSummary,
        cx: &mut Context<Self>,
    ) {
        let title = s.display_title();
        self.open_session(&s.agent_id, &s.id, &s.cwd, &title, cx);
    }

    pub(super) fn on_pane_event(
        &mut self,
        _: &Entity<SessionPane>,
        event: &SessionPaneEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.clone() {
            SessionPaneEvent::Leave => self.go(Page::Sessions, cx),
            SessionPaneEvent::Fork { turn, message_id } => {
                self.request_fork(&turn, &message_id, cx)
            }
            SessionPaneEvent::OpenToolImage(id) => {
                self.pane
                    .update(cx, |pane, cx| pane.show_tool_image(&id, cx));
            }
            SessionPaneEvent::OpenImage { images, index } => {
                self.open_preview(images, index, window, cx)
            }
            SessionPaneEvent::ReplaceImage { tool_call, image } => {
                self.replace_preview_image(&tool_call, image, cx)
            }
            SessionPaneEvent::ConfirmUndo(message_id) => {
                if let Some(key) = self.main_key(cx) {
                    self.confirm_undo = Some((key, message_id));
                    cx.notify();
                }
            }
            SessionPaneEvent::Worktree(action) => self.open_worktree_dialog(action, window, cx),
            SessionPaneEvent::DebugEvents { agent, session } => {
                self.open_debug_events(&agent, Some(session), window, cx)
            }
            SessionPaneEvent::Delegates => self.open_delegate_dialog(window, cx),
            SessionPaneEvent::ModelPicker => self.open_model_picker(window, cx),
            SessionPaneEvent::NewSessionIn { cwd, agent } => {
                self.new_session_in(cwd, agent, window, cx)
            }
            SessionPaneEvent::ConnectorSettings => {
                self.settings.tab = super::settings::SettingsTab::Connectors;
                self.go(Page::Settings, cx);
            }
            // Only the quick panel's pane asks for it.
            SessionPaneEvent::OpenInMain => {}
        }
    }

    pub(super) fn on_cards_event(
        &mut self,
        _: &Entity<super::inbox::RequestCards>,
        event: &RequestCardsEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RequestCardsEvent::OpenSession(target) => self.open_ref(target.clone(), cx),
        }
    }

    /// The Session page: the pane, or what the window is waiting for.
    pub(super) fn render_session_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.pane.read(cx).session().is_some() {
            let reserved = self.sidebar_width(cx);
            self.pane.update(cx, |pane, _| pane.reserved_w = reserved);
            return self.pane.clone().into_any_element();
        }
        let p = *crate::theme::palette(cx);
        let busy = self.start.launch.busy;
        let err = self.start.launch.error.clone();
        let progress = self.start.launch.label();
        gpui_kit::component::v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .text_color(p.muted)
            .when(busy, |el| {
                el.child(kit::spinner("starting", 22., p.accent))
                    .child(progress)
            })
            .when(!busy, |el| {
                el.child(err.unwrap_or_else(|| "No session open.".into()))
                    .child(
                        kit::button("back-start")
                            .label("Back to Start")
                            .on_click(cx.listener(|this, _, _, cx| this.go(Page::Start, cx))),
                    )
            })
            .into_any_element()
    }
}

impl QmtApp {
    /// Show a check on the control that copied `key` for a moment.
    pub(super) fn flash_copied(&mut self, key: String, cx: &mut Context<Self>) {
        self.copied = Some(key.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1200))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.copied.as_deref() == Some(key.as_str()) {
                    this.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
impl QmtApp {
    /// Change the transcript state of the main pane's session.
    pub(super) fn edit_main_for_test<R>(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut SessionView) -> R,
    ) -> R {
        let session = self
            .pane
            .read(cx)
            .session()
            .cloned()
            .expect("a session is open");
        session.update(cx, |o, _| edit(&mut o.view))
    }
}

/// A window whose root is a pane showing `view` of `store`.
#[cfg(test)]
pub(super) fn open_pane_for_test(
    cx: &mut TestAppContext,
    store: AgentsStore,
    view: SessionView,
) -> (AnyWindowHandle, Entity<SessionPane>) {
    open_pane_with_density_for_test(cx, store, view, Density::Comfortable)
}

/// [`open_pane_for_test`] at `density`.
#[cfg(test)]
pub(super) fn open_pane_with_density_for_test(
    cx: &mut TestAppContext,
    store: AgentsStore,
    view: SessionView,
    density: Density,
) -> (AnyWindowHandle, Entity<SessionPane>) {
    let (store, session) = cx.update(|cx| {
        let store = cx.new(|_| store);
        let session = store.update(cx, |s, cx| s.adopt_for_test(view, cx));
        (store, session)
    });
    let (handle, pane) = crate::ui::test_window::open(cx, None, |window, cx| {
        cx.new(|cx| SessionPane::with_density(store, SmoothScroll::default(), density, window, cx))
    });
    pane.update(cx, |pane, cx| pane.show(session, cx));
    (handle, pane)
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, EntityId, TestAppContext, px};
    use serde_json::json;

    use super::{
        AgentsStore, SessionKey, SessionPane, SessionRef, SessionView, SmoothScroll,
        open_pane_for_test,
    };
    use crate::ui::inbox::{RequestCards, RequestFilter};

    /// The composer builds its inputs, which need a window and the theme.
    fn composer(cx: &mut TestAppContext) -> super::ComposerState {
        use gpui_kit::component::input::InputState;
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let (_, window) = cx.add_window_view(InputState::new);
        window.update(|window, cx| super::ComposerState::new(1, 4, window, cx))
    }

    #[gpui_kit::test]
    fn an_edit_resets_the_slash_cursor_and_dismissal(cx: &mut TestAppContext) {
        let mut composer = composer(cx);
        composer.slash_cursor = 3;
        composer.slash_dismissed = Some("/co".into());
        composer.blocked = Some(super::Blocked::TurnRunning);
        composer.on_edit();
        assert_eq!(composer.slash_cursor, 0);
        assert_eq!(composer.slash_dismissed, None);
        assert_eq!(composer.blocked, None);
    }

    #[test]
    fn closing_the_chrome_closes_every_popover() {
        let mut chrome = super::ChromeState::default();
        assert!(!chrome.close_popover(), "nothing is open");
        chrome.waiting_open = true;
        chrome.details_open = true;
        chrome.menu_open = true;
        // One popover at a time, the waiting list first.
        assert!(chrome.close_popover());
        assert!(!chrome.waiting_open && chrome.details_open && chrome.menu_open);
        assert!(chrome.close_popover());
        assert!(chrome.close_popover());
        assert!(!chrome.close_popover());

        // `close_all` closes the details and the menu together and leaves the
        // plan and the waiting list as the user had them.
        chrome.details_open = true;
        chrome.menu_open = true;
        chrome.plan_open = true;
        chrome.waiting_open = true;
        chrome.close_all();
        assert!(!chrome.details_open && !chrome.menu_open);
        assert!(chrome.plan_open && chrome.waiting_open);
    }

    #[gpui_kit::test]
    fn edit_card_viewers_are_dropped_when_the_session_changes(cx: &mut TestAppContext) {
        let mut items = super::ItemsState::default();
        let view = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
            let mut call = crate::session::ToolCall::default();
            call.diffs = vec![crate::session::Diff {
                path: "a.txt".into(),
                old: Some("a\n".into()),
                new: "b\n".into(),
                old_start: None,
                new_start: None,
                snippet: true,
            }];
            let patch = crate::session::patch::TurnPatch::build("", [&call]);
            crate::ui::diff_view::DiffView::new(
                &patch,
                vec![],
                crate::store::DiffLayout::Unified,
                "",
                cx,
            )
        });
        items.retain_for_session("a/s1".into());
        items.diff_cards.insert("call".into(), view);
        items.retain_for_session("a/s1".into());
        assert_eq!(items.diff_cards.len(), 1, "same session: kept");
        items.retain_for_session("a/s2".into());
        assert!(items.diff_cards.is_empty(), "another session: dropped");
        assert_eq!(items.diff_cards_session, "a/s2");
    }

    struct Rig {
        window: AnyWindowHandle,
        main: Entity<SessionPane>,
        store: Entity<AgentsStore>,
    }

    fn rig(cx: &mut TestAppContext) -> Rig {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let (_, requests) = store.rpc_for_test("test-agent");
        // Nothing answers the loads: the sessions stay loading, which is
        // all these tests need.
        std::mem::forget(requests);
        let (window, main) = open_pane_for_test(
            cx,
            store,
            SessionView::new("test-agent", "p", "/w", "Parent"),
        );
        let store = main.read_with(cx, |pane, _| pane.store.clone());
        Rig {
            window,
            main,
            store,
        }
    }

    /// A second pane, as the quick panel has one, on the same store.
    fn second_pane(cx: &mut TestAppContext, rig: &Rig) -> Entity<SessionPane> {
        let store = rig.store.clone();
        cx.update_window(rig.window, |_, window, cx| {
            cx.new(|cx| SessionPane::new(store, SmoothScroll::default(), window, cx))
        })
        .unwrap()
    }

    fn shown(cx: &mut TestAppContext, pane: &Entity<SessionPane>) -> Option<String> {
        pane.read_with(cx, |pane, cx| pane.key(cx).map(|k| k.session.to_string()))
    }

    fn back(cx: &mut TestAppContext, pane: &Entity<SessionPane>) -> Vec<String> {
        pane.read_with(cx, |pane, _| {
            pane.back
                .iter()
                .map(|r| r.key.session.to_string())
                .collect()
        })
    }

    fn entity_of(cx: &mut TestAppContext, pane: &Entity<SessionPane>) -> Option<EntityId> {
        pane.read_with(cx, |p, _| p.session().map(|s| s.entity_id()))
    }

    fn child(cx: &mut TestAppContext, pane: &Entity<SessionPane>, id: &str) {
        cx.update(|cx| pane.update(cx, |p, cx| p.open_child("test-agent", id, cx)));
    }

    fn go_back(cx: &mut TestAppContext, pane: &Entity<SessionPane>) {
        cx.update(|cx| pane.update(cx, |p, cx| p.go_back(cx)));
    }

    fn open_parent(cx: &mut TestAppContext, pane: &Entity<SessionPane>) {
        cx.update(|cx| {
            pane.update(cx, |pane, cx| {
                pane.open(
                    SessionRef {
                        key: SessionKey::new("test-agent", "p"),
                        cwd: "/w".into(),
                        title: "Parent".into(),
                    },
                    cx,
                )
            })
        });
    }

    #[gpui_kit::test]
    fn child_and_back_in_one_pane(cx: &mut TestAppContext) {
        let rig = rig(cx);
        child(cx, &rig.main, "c");
        // A grandchild: Back walks up the chain one step at a time.
        child(cx, &rig.main, "g");
        let at = (shown(cx, &rig.main), back(cx, &rig.main));
        assert_eq!(at, (Some("g".into()), vec!["p".to_string(), "c".into()]));
        go_back(cx, &rig.main);
        assert_eq!(shown(cx, &rig.main).as_deref(), Some("c"));
        go_back(cx, &rig.main);
        let at = (shown(cx, &rig.main), back(cx, &rig.main));
        assert_eq!(at, (Some("p".into()), Vec::new()));
    }

    #[gpui_kit::test]
    fn child_in_main_does_not_move_quick(cx: &mut TestAppContext) {
        let rig = rig(cx);
        let quick = second_pane(cx, &rig);
        open_parent(cx, &quick);
        // The same open session in both panes.
        assert_eq!(entity_of(cx, &quick), entity_of(cx, &rig.main));
        let parent = entity_of(cx, &rig.main);

        child(cx, &rig.main, "c");
        assert_eq!(shown(cx, &rig.main).as_deref(), Some("c"));
        let quick_at = (shown(cx, &quick), back(cx, &quick));
        assert_eq!(quick_at, (Some("p".into()), Vec::new()));

        // Going back in the main pane finds the parent still open: no new load.
        go_back(cx, &rig.main);
        assert_eq!(shown(cx, &rig.main).as_deref(), Some("p"));
        assert_eq!(entity_of(cx, &rig.main), parent);
    }

    #[gpui_kit::test]
    fn reload_keeps_back_stack(cx: &mut TestAppContext) {
        let rig = rig(cx);
        child(cx, &rig.main, "c");
        cx.update(|cx| rig.main.update(cx, |p, cx| p.reload(cx)));
        let at = (shown(cx, &rig.main), back(cx, &rig.main));
        assert_eq!(at, (Some("c".into()), vec!["p".to_string()]));
        go_back(cx, &rig.main);
        assert_eq!(shown(cx, &rig.main).as_deref(), Some("p"));
    }

    fn ask(cx: &mut TestAppContext, store: &Entity<AgentsStore>, id: u64, session: &str) {
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.request_for_test(
                    "test-agent",
                    id,
                    "session/request_permission",
                    json!({
                        "sessionId": session,
                        "toolCall": { "toolCallId": format!("t{id}"), "title": "Run ls", "kind": "execute" },
                        "options": [
                            { "optionId": "o", "name": "Allow", "kind": "allow_once" },
                            { "optionId": "r", "name": "Reject", "kind": "reject_once" }
                        ],
                    }),
                    cx,
                )
            })
        });
    }

    fn listed(
        cx: &mut TestAppContext,
        cards: &Entity<RequestCards>,
        filter: RequestFilter,
    ) -> usize {
        cards.read_with(cx, |cards, cx| cards.keys(&filter, cx).len())
    }

    #[gpui_kit::test]
    fn pane_shows_only_its_sessions_requests(cx: &mut TestAppContext) {
        let rig = rig(cx);
        ask(cx, &rig.store, 1, "p");
        ask(cx, &rig.store, 2, "other");
        ask(cx, &rig.store, 3, "p");
        let cards = rig.main.read_with(cx, |p, _| p.cards.clone());
        let mine = RequestFilter::Session(SessionKey::new("test-agent", "p"));
        let theirs = RequestFilter::Session(SessionKey::new("test-agent", "other"));
        assert_eq!(listed(cx, &cards, mine), 2);
        assert_eq!(listed(cx, &cards, theirs), 1);
        // The Inbox lists every one of them.
        assert_eq!(listed(cx, &cards, RequestFilter::All), 3);
    }

    #[gpui_kit::test]
    fn answer_in_pane_resolves_inbox(cx: &mut TestAppContext) {
        let rig = rig(cx);
        ask(cx, &rig.store, 1, "p");
        assert_eq!(rig.store.read_with(cx, |s, _| s.pending_request_count()), 1);
        let cards = rig.main.read_with(cx, |p, _| p.cards.clone());
        let mine = RequestFilter::Session(SessionKey::new("test-agent", "p"));
        let key = cards.read_with(cx, |c, cx| c.keys(&mine, cx).remove(0));
        // The pane's own card answers it.
        cx.update(|cx| cards.update(cx, |c, cx| c.request_action(&key, "o", cx)));
        cx.run_until_parked();
        // It leaves the Inbox's pending count and the pane's list.
        assert_eq!(rig.store.read_with(cx, |s, _| s.pending_request_count()), 0);
        assert_eq!(listed(cx, &cards, mine), 0);
    }

    // desktop-input-request-help / Copy a question with options (the card's
    // Copy puts the request's text on the clipboard)
    #[gpui_kit::test]
    fn copy_on_an_elicitation_card_copies_the_question(cx: &mut TestAppContext) {
        use gpui_kit::VisualTestContext;
        use gpui_kit::test::TestWindowExt as _;

        let rig = rig(cx);
        cx.update(|cx| {
            rig.store.update(cx, |s, cx| {
                s.request_for_test(
                    "test-agent",
                    7,
                    "elicitation/create",
                    json!({
                        "sessionId": "p",
                        "message": "Which store should the cache use?",
                        "requestedSchema": {
                            "type": "object", "title": "Pick a database",
                            "properties": { "store": { "type": "string", "title": "Store",
                                "oneOf": [ { "const": "sqlite", "title": "SQLite" },
                                           { "const": "redis", "title": "Redis" } ] } },
                        },
                    }),
                    cx,
                )
            })
        });
        cx.update_window(rig.window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let mut vcx = VisualTestContext::from_window(rig.window, cx);
        let copy = vcx
            .debug_bounds("request-copy")
            .expect("the card's Copy button");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        let expected = rig.store.read_with(cx, |s, _| {
            crate::store::request_help::request_text(&s.requests()[0]).unwrap()
        });
        assert_eq!(copied, expected);
        assert!(
            copied.contains("Which store should the cache use?"),
            "{copied}"
        );
        assert!(copied.contains("- SQLite\n- Redis\n"), "{copied}");
    }

    // desktop-input-request-help / Permission cards have no copy action
    #[gpui_kit::test]
    fn permission_cards_have_no_copy_action(cx: &mut TestAppContext) {
        use gpui_kit::VisualTestContext;
        use gpui_kit::test::TestWindowExt as _;

        let rig = rig(cx);
        ask(cx, &rig.store, 1, "p");
        cx.update_window(rig.window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        let mut vcx = VisualTestContext::from_window(rig.window, cx);
        assert!(vcx.debug_bounds("request-card").is_some(), "the card");
        assert!(vcx.debug_bounds("request-copy").is_none());
    }

    /// A pane over a long conversation, and a question the agent asks in it
    /// with a text field.
    struct Asked {
        window: AnyWindowHandle,
        pane: Entity<SessionPane>,
        /// What the app sends to the agent.
        sent: async_channel::Receiver<String>,
    }

    impl Asked {
        fn new(cx: &mut TestAppContext) -> Self {
            cx.update(|cx| {
                gpui_kit::init(cx);
                crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
            });
            let mut view = SessionView::new("test-agent", "p", "/w", "Parent");
            for i in 0..60 {
                view.apply(&json!({ "sessionUpdate": "user_message_chunk",
                    "messageId": format!("u{i}"),
                    "content": { "type": "text", "text": format!("Message {i}") } }));
            }
            let mut store = crate::store::automations::schedule_ui_fixture();
            let (_, sent) = store.rpc_for_test("test-agent");
            let (window, pane) = open_pane_for_test(cx, store, view);
            let asked = Self { window, pane, sent };
            asked.draw(cx);
            asked
        }

        fn ask(&self, cx: &mut TestAppContext) {
            let store = self.pane.read_with(cx, |pane, _| pane.store.clone());
            store.update(cx, |s, cx| {
                let params = json!({ "sessionId": "p", "message": "What should I call it?",
                    "requestedSchema": { "type": "object",
                        "properties": { "name": { "type": "string", "title": "Name" } } } });
                s.request_for_test("test-agent", 7, "elicitation/create", params, cx)
            });
            self.draw(cx);
        }

        /// Ask for a permission that nothing waits for.
        fn ask_permission(&self, cx: &mut TestAppContext) {
            self.ask_with_tool(
                cx,
                json!({ "toolCallId": "t", "title": "Pretend", "kind": "execute" }),
            );
        }

        fn ask_with_tool(&self, cx: &mut TestAppContext, tool: serde_json::Value) {
            let store = self.pane.read_with(cx, |pane, _| pane.store.clone());
            store.update(cx, |s, cx| {
                let params = json!({ "sessionId": "p", "toolCall": tool,
                    "options": [{ "optionId": "yes", "name": "Allow", "kind": "allow_once" }] });
                s.request_for_test("test-agent", 7, "session/request_permission", params, cx)
            });
            self.draw(cx);
        }

        /// The answers the agent got since the last call, and how many
        /// requests still wait.
        fn answers(&self, cx: &mut TestAppContext) -> (Vec<serde_json::Value>, usize) {
            let answers = std::iter::from_fn(|| self.sent.try_recv().ok())
                .map(|line| serde_json::from_str::<serde_json::Value>(&line).unwrap())
                .filter(|m| m["id"] == 7 && m.get("method").is_none())
                .map(|m| m["result"]["outcome"]["optionId"].clone())
                .collect();
            let store = self.pane.read_with(cx, |pane, _| pane.store.clone());
            (
                answers,
                store.read_with(cx, |s, _| s.pending_request_count()),
            )
        }

        fn draw(&self, cx: &mut TestAppContext) {
            use gpui_kit::test::TestWindowExt as _;
            // Twice: the floating area's height is known after the first.
            for _ in 0..2 {
                cx.run_until_parked();
                cx.update_window(self.window, |_, window, cx| window.render_frame(cx))
                    .unwrap();
            }
        }

        fn scroll(&self, cx: &mut TestAppContext, by: f32) {
            self.pane.update(cx, |pane, _| {
                pane.transcript.list.scroll_by(gpui_kit::px(by))
            });
            self.draw(cx);
        }

        /// The card's bounds, when it is in the window.
        fn bounds(
            &self,
            cx: &mut TestAppContext,
            selector: &'static str,
        ) -> Option<gpui_kit::Bounds<gpui_kit::Pixels>> {
            gpui_kit::VisualTestContext::from_window(self.window, cx).debug_bounds(selector)
        }

        fn click(&self, cx: &mut TestAppContext, at: gpui_kit::Point<gpui_kit::Pixels>) {
            gpui_kit::VisualTestContext::from_window(self.window, cx)
                .simulate_click(at, gpui_kit::Modifiers::none());
            self.draw(cx);
        }

        fn top(&self, cx: &mut TestAppContext) -> (usize, gpui_kit::Pixels) {
            let top = self
                .pane
                .read_with(cx, |pane, _| pane.scroll_top_for_test());
            (top.item_ix, top.offset_in_item)
        }

        /// What is typed into the question's field.
        fn typed(&self, cx: &mut TestAppContext) -> serde_json::Value {
            self.pane.read_with(cx, |pane, cx| {
                pane.store.read(cx).requests()[0].drafts[0].value.clone()
            })
        }
    }

    fn approval(cx: &mut TestAppContext, input: serde_json::Value) -> Asked {
        let asked = Asked::new(cx);
        asked.ask_with_tool(
            cx,
            json!({ "toolCallId": "t", "title": "Run shell",
                "kind": "execute", "rawInput": input }),
        );
        assert!(asked.bounds(cx, "request-card").is_some());
        asked
    }

    #[gpui_kit::test]
    fn approval_arguments_one_line(cx: &mut TestAppContext) {
        let asked = approval(cx, json!({"command": "printf hello"}));
        let text = asked
            .bounds(cx, "approval-arguments:printf hello")
            .expect("command");
        assert!(text.size.height < px(40.));
    }

    #[gpui_kit::test]
    fn approval_arguments_long_script(cx: &mut TestAppContext) {
        let script = (1..=200)
            .map(|i| format!("  echo line {i}\n"))
            .collect::<String>();
        let asked = approval(cx, json!({"command": script}));
        let selector = Box::leak(format!("approval-arguments:{script}").into_boxed_str());
        let text = asked
            .bounds(cx, selector)
            .expect("all script lines and trailing newline");
        let viewport = asked
            .bounds(cx, "approval-viewport")
            .expect("scroll viewport");
        let allow = asked
            .bounds(cx, "request-action:yes:Allow")
            .expect("Allow button");
        assert!(text.size.height > viewport.size.height);
        assert!(viewport.size.height <= px(200.));
        assert!(viewport.bottom() <= allow.top());

        let mut visual = gpui_kit::VisualTestContext::from_window(asked.window, cx);
        visual.simulate_event(gpui_kit::ScrollEvent {
            position: viewport.center(),
            delta: gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), -text.size.height)),
            modifiers: Default::default(),
            touch_phase: gpui_kit::TouchPhase::Moved,
            source: gpui_kit::ScrollSource::Pointer,
        });
        asked.draw(cx);
        let end = asked.bounds(cx, selector).expect("scrolled script");
        assert!(end.top() < text.top());
        assert!((end.bottom() - viewport.bottom()).abs() <= px(1.));
        assert_eq!(asked.bounds(cx, "request-action:yes:Allow"), Some(allow));
    }

    #[gpui_kit::test]
    fn approval_arguments_multiple(cx: &mut TestAppContext) {
        let asked = approval(
            cx,
            json!({"command": "printf hello\n\nprintf world", "cwd": "/work", "timeout": 30}),
        );
        assert!(asked.bounds(cx, "approval-arguments:command: printf hello\n\nprintf world\ncwd: /work\ntimeout: 30").is_some());
    }

    #[gpui_kit::test]
    fn approval_arguments_with_hook_reason(cx: &mut TestAppContext) {
        let asked = Asked::new(cx);
        let session = asked
            .pane
            .read_with(cx, |pane, _| pane.session().unwrap().clone());
        session.update(cx, |session, cx| {
            session
                .view
                .apply(&json!({"sessionUpdate": "tool_call", "toolCallId": "t",
                "title": "Run shell", "kind": "execute", "status": "in_progress"}));
            cx.notify();
        });
        asked.ask_with_tool(
            cx,
            json!({"toolCallId": "t", "title": "Review the script",
                "kind": "execute", "rawInput": {"command": "printf hello"}}),
        );
        assert!(asked.bounds(cx, "request-detail:Review the script (execute) needs approval before the agent can continue. Tool: shell.").is_some());
        assert!(
            asked
                .bounds(cx, "approval-arguments:printf hello")
                .is_some()
        );
    }

    #[gpui_kit::test]
    fn approval_arguments_leave_the_merge_card_intact(cx: &mut TestAppContext) {
        let asked = Asked::new(cx);
        asked.ask_with_tool(
            cx,
            json!({"toolCallId": "t", "title": "Run accept_delegation_result", "kind": "edit",
                "rawInput": {"delegation_id": "d1", "result_commit": "4f1c9e2"}}),
        );
        assert!(asked.bounds(cx, "request-action:yes:Accept").is_some());
        assert!(asked.bounds(cx, "approval-viewport").is_none());
    }

    /// Another interface size keeps the reader's place: the same part of the
    /// same row at the top, or the end of the chat.
    #[gpui_kit::test]
    fn another_interface_size_keeps_the_place(cx: &mut TestAppContext) {
        let asked = Asked::new(cx);
        let resize = |cx: &mut TestAppContext, size: f32| {
            cx.update(|cx| {
                gpui_kit::component::Theme::update(cx, |t| t.font_size = px(size));
            });
            asked.draw(cx);
        };
        let at_end = |cx: &mut TestAppContext| {
            (asked.pane).read_with(cx, |pane, _| pane.transcript.list.is_following_tail())
        };
        resize(cx, 24.);
        assert!(at_end(cx));
        resize(cx, 16.);

        asked.scroll(cx, -710.);
        let (row, inside) = asked.top(cx);
        assert!(inside > px(4.), "inside a row: {inside:?}");
        resize(cx, 24.);
        let (row_24, inside_24) = asked.top(cx);
        assert_eq!(row_24, row);
        assert!(
            (inside_24 - inside * 1.5).abs() < px(1.),
            "{inside:?} at 16, {inside_24:?} at 24"
        );
        resize(cx, 16.);
        let (back, inside_16) = asked.top(cx);
        assert_eq!(back, row);
        assert!((inside_16 - inside).abs() < px(1.));
        assert!(!at_end(cx));
    }

    /// A question is the transcript's last row: the chat follows to it, it
    /// scrolls away with the text, and what is typed into it stays and can be
    /// typed on. The dock says that the agent waits, and a click goes back.
    #[gpui_kit::test]
    fn a_question_scrolls_with_the_transcript(cx: &mut TestAppContext) {
        let asked = Asked::new(cx);
        asked.ask(cx);
        let card = asked.bounds(cx, "request-card").expect("the chat follows");
        asked.click(
            cx,
            gpui_kit::point(card.center().x, card.bottom() - px(75.)),
        );
        let mut vcx = gpui_kit::VisualTestContext::from_window(asked.window, cx);
        vcx.simulate_input("Rosa");
        assert_eq!(asked.typed(cx), "Rosa");

        asked.scroll(cx, -2000.);
        let window = asked.bounds(cx, "activity-bar").expect("Input needed");
        assert!(
            asked
                .bounds(cx, "request-card")
                .is_none_or(|card| card.top() > window.bottom()),
            "it is not over the text"
        );
        let mut vcx = gpui_kit::VisualTestContext::from_window(asked.window, cx);
        vcx.simulate_input("lie");
        asked.draw(cx);
        assert_eq!(asked.typed(cx), "Rosalie", "the field kept the keyboard");

        let bar = asked.bounds(cx, "activity-bar").expect("Input needed");
        asked.click(cx, bar.center());
        let back = asked.bounds(cx, "request-card").expect("the question");
        assert_eq!(back, card);
        assert_eq!(asked.typed(cx), "Rosalie");
    }

    /// What floats over the transcript's end keeps a click from a button of
    /// a card that scrolled under it: the permission is not answered. The
    /// wheel still scrolls the transcript, the composer takes text, and a
    /// click on the button itself answers.
    #[gpui_kit::test]
    fn a_covered_button_is_not_clicked(cx: &mut TestAppContext) {
        const ALLOW: &str = "request-action:yes:Allow";
        for cover in ["activity-bar", "composer-input", "session-detached"] {
            let asked = Asked::new(cx);
            if cover == "session-detached" {
                let session = asked.pane.read_with(cx, |p, _| p.session().cloned());
                session.expect("a session").update(cx, |o, _| {
                    o.view
                        .load(json!({ "_meta": { "querymt": { "remoteAttachment": {
                        "state": "detached", "reason": "owner_unreachable", "nodeId": "n" } } } }))
                });
            }
            asked.ask_permission(cx);
            let covered = (0..200).find_map(|_| {
                let button = asked.bounds(cx, ALLOW)?;
                let over = asked.bounds(cx, cover)?.intersect(&button);
                if over.size.height > px(12.) && over.size.width > px(4.) {
                    return Some(over.center());
                }
                asked.scroll(cx, -3.);
                None
            });
            let at = covered.unwrap_or_else(|| panic!("{cover} never covers the button"));

            let top = asked.top(cx);
            gpui_kit::VisualTestContext::from_window(asked.window, cx).simulate_event(
                gpui_kit::ScrollEvent {
                    position: at,
                    delta: gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(9.))),
                    ..Default::default()
                },
            );
            asked.draw(cx);
            assert_ne!(asked.top(cx), top, "the wheel over {cover}");
            asked.scroll(cx, 9.);
            assert_eq!(asked.top(cx), top);

            asked.click(cx, at);
            assert_eq!(asked.answers(cx), (vec![], 1), "a click on {cover}");
            if cover == "composer-input" {
                gpui_kit::VisualTestContext::from_window(asked.window, cx).simulate_input("hi");
                assert_eq!(asked.pane.read_with(cx, |p, cx| p.draft(cx)), "hi");
            }

            asked.scroll(cx, 2000.);
            let button = asked.bounds(cx, ALLOW).expect("in view");
            asked.click(cx, button.center());
            assert_eq!(asked.answers(cx), (vec![json!("yes")], 0), "{cover}");
        }
    }

    /// The reader's place stays when a question arrives below it and when it
    /// is answered from somewhere else.
    #[gpui_kit::test]
    fn a_question_does_not_move_the_reader(cx: &mut TestAppContext) {
        let asked = Asked::new(cx);
        asked.scroll(cx, -500.);
        let reading = asked.top(cx);
        asked.ask(cx);
        assert!(asked.bounds(cx, "activity-bar").is_some(), "Input needed");
        assert_eq!(asked.top(cx), reading);
        let store = asked.pane.read_with(cx, |pane, _| pane.store.clone());
        store.update(cx, |s, cx| s.retire_requests_for_test("test-agent", cx));
        asked.draw(cx);
        assert_eq!(asked.top(cx), reading);
    }

    // ── Delegate pill and the child session (delegation-slots-per-session 4.3) ──

    /// A session `p` with one delegate call `t1` to `coder` that waits for a
    /// delegation slot, in a running turn so its tool row shows.
    fn queued_delegation_view() -> SessionView {
        let mut view = SessionView::new("test-agent", "p", "/w", "Parent");
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": { "type": "text", "text": "split the work" } }),
        );
        view.apply(&json!({ "sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": "delegate", "status": "completed",
            "rawInput": { "target_agent_id": "coder", "objective": "fix the build" } }));
        view.apply(
            &json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1",
            "_meta": { "querymt": { "delegation": {
                "delegationId": "d1", "stage": "queued" } } } }),
        );
        view.phase = "running".into();
        view
    }

    /// The delegate pill's call, from the shown session's view.
    fn pill_call(
        cx: &mut TestAppContext,
        pane: &Entity<SessionPane>,
    ) -> Option<std::sync::Arc<crate::session::ToolCall>> {
        pane.read_with(cx, |pane, cx| {
            pane.view(cx)?
                .items
                .iter()
                .filter_map(|item| match &item.kind {
                    crate::session::ItemKind::Work(entries) => Some(entries),
                    _ => None,
                })
                .flatten()
                .find_map(|entry| match entry {
                    crate::session::WorkEntry::Tool(call) => Some(call.clone()),
                    _ => None,
                })
        })
    }

    /// Flush the sessions' timers, keep the tool call's work group open (a
    /// settled turn folds it) and draw a frame.
    fn settle(cx: &mut TestAppContext, window: AnyWindowHandle, pane: &Entity<SessionPane>) {
        use gpui_kit::test::TestWindowExt as _;
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(50));
        cx.run_until_parked();
        cx.update(|cx| {
            pane.update(cx, |pane, cx| {
                let keys: Vec<String> = pane
                    .view(cx)
                    .map(|view| {
                        view.items
                            .iter()
                            .filter(|item| matches!(item.kind, crate::session::ItemKind::Work(_)))
                            .map(|item| item.key.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                pane.items.expanded.extend(keys);
                cx.notify();
            })
        });
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }

    fn click_the_pill(cx: &mut TestAppContext, window: AnyWindowHandle) {
        let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
        let pill = vcx
            .debug_bounds("delegate-pill-t1")
            .expect("the pill shows");
        vcx.simulate_click(pill.center(), gpui_kit::Modifiers::none());
    }

    // desktop-delegation-status / Queued pill becomes a link when the child is created
    #[gpui_kit::test]
    fn queued_pill_becomes_a_link_when_the_child_is_created(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let (_, requests) = store.rpc_for_test("test-agent");
        std::mem::forget(requests);
        let (window, pane) = open_pane_for_test(cx, store, queued_delegation_view());
        let store = pane.read_with(cx, |pane, _| pane.store.clone());
        settle(cx, window, &pane);

        let call = pill_call(cx, &pane).expect("the delegate call");
        assert_eq!(call.delegation_stage.as_deref(), Some("queued"));
        assert_eq!(call.child_session, None);
        // Clicking the queued pill does nothing.
        click_the_pill(cx, window);
        settle(cx, window, &pane);
        assert_eq!(shown(cx, &pane).as_deref(), Some("p"));

        // The agent creates the child while the session is open: the child's
        // announcement, then the session reference on the delegate call.
        for update in [
            json!({ "sessionUpdate": "subagent_update", "sessionId": "c1", "title": "coder",
                "state": { "state": "running" },
                "_meta": { "querymt": { "delegationId": "d1" } } }),
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1",
                "content": [{ "type": "session", "sessionId": "c1" }] }),
        ] {
            cx.update(|cx| {
                store.update(cx, |s, cx| {
                    s.notify_for_test(
                        "test-agent",
                        "session/update",
                        json!({ "sessionId": "p", "update": update }),
                        cx,
                    )
                })
            });
        }
        settle(cx, window, &pane);

        let call = pill_call(cx, &pane).expect("the delegate call");
        assert_eq!(call.child_session.as_deref(), Some("c1"));
        assert_eq!(call.delegation_stage, None, "the stage ends with the link");

        click_the_pill(cx, window);
        settle(cx, window, &pane);
        assert_eq!(shown(cx, &pane).as_deref(), Some("c1"));
        assert_eq!(
            back(cx, &pane),
            vec!["p".to_string()],
            "Back returns to the parent"
        );
    }

    /// A delegate may work in its own worktree, which the session list does
    /// not say: its load leaves the folder open and the answer names it. What
    /// the agent says about the delegate goes first, and one that is not
    /// QueryMT's means the parent's folder when it says nothing (ACP).
    #[gpui_kit::test]
    fn a_delegate_opens_in_its_own_folder(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        for (querymt, reported, asked) in [
            (true, None, ""),
            (true, Some("/wt/c1"), "/wt/c1"),
            (false, None, "/w"),
            (false, Some("/wt/c1"), "/wt/c1"),
        ] {
            let mut store = crate::store::automations::schedule_ui_fixture();
            let (rpc, requests) = store.rpc_for_test("test-agent");
            let connection = &mut store.runtime_mut_for_test("test-agent").connection;
            connection.capabilities = querymt.then(|| json!({ "methods": [] }));
            let mut parent = SessionView::new("test-agent", "p", "/w", "Parent");
            let mut update = json!({ "sessionUpdate": "subagent_update", "sessionId": "c1",
                "title": "coder", "state": { "state": "running" } });
            if let Some(cwd) = reported {
                update["cwd"] = json!(cwd);
            }
            parent.session_update(&json!({ "sessionId": "p", "update": update }));
            let (_window, pane) = open_pane_for_test(cx, store, parent);
            child(cx, &pane, "c1");
            cx.run_until_parked();
            let load = std::iter::from_fn(|| requests.try_recv().ok())
                .map(|text| serde_json::from_str::<serde_json::Value>(&text).unwrap())
                .find(|r| r["method"] == "session/load")
                .expect("the delegate is loaded");
            assert_eq!(load["params"]["cwd"], asked, "{querymt} {reported:?}");

            let workspace = json!({ "execution": "worktree", "workspaceId": "ws",
                "sessionCwd": "/wt/c1", "checkoutPath": "/wt/c1", "branch": "qmt/c1",
                "baseline": "commit" });
            rpc.handle(
                &json!({ "id": load["id"], "result": { "_meta": { "querymt": {
                    "sessionWorkspace": workspace } } } })
                .to_string(),
            );
            cx.run_until_parked();
            let folder = |cx: &mut TestAppContext| {
                pane.read_with(cx, |pane, cx| pane.current_ref(cx).unwrap().cwd)
            };
            assert_eq!(folder(cx), "/wt/c1", "the delegate's own");
            pane.read_with(cx, |pane, cx| {
                let worktree = pane.session().unwrap().read(cx).worktree.clone();
                let checkout = worktree.and_then(|w| w.checkout_path);
                assert_eq!(checkout.as_deref(), Some("/wt/c1"), "for the details");
            });
            go_back(cx, &pane);
            assert_eq!(shown(cx, &pane).as_deref(), Some("p"));
            assert_eq!(folder(cx), "/w");
        }
    }

    // desktop-delegation-status / Pill of a session opened after the child was created
    #[gpui_kit::test]
    fn pill_of_a_session_opened_after_the_child_was_created(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let (window, pane) = open_pane_for_test(
            cx,
            store,
            SessionView::new("test-agent", "other", "/w", "Other"),
        );
        // Open `q`, a session that was not open while its delegation waited
        // and created child `c1`.
        cx.update(|cx| {
            pane.update(cx, |pane, cx| {
                pane.open(
                    SessionRef {
                        key: SessionKey::new("test-agent", "q"),
                        cwd: "/w".into(),
                        title: "Parent".into(),
                    },
                    cx,
                )
            })
        });
        cx.run_until_parked();
        let load = std::iter::from_fn(|| requests.try_recv().ok())
            .map(|text| serde_json::from_str::<serde_json::Value>(&text).unwrap())
            .find(|r| r["method"] == "session/load" && r["params"]["sessionId"] == "q")
            .expect("the load of q");

        let event = |seq: i64, kind: &str, data: serde_json::Value| {
            json!({ "seq": seq, "session_seq": seq, "timestamp": 1000 + seq,
                "session_id": "q", "origin": "local",
                "kind": { "type": kind, "data": data } })
        };
        let totals = json!({ "knownSubtotalUsd": 0.0, "completeTotalUsd": 0.0,
            "complete": true, "billing": "empty", "reasons": [], "pricedAttempts": 0,
            "excludedAttempts": 0, "unresolvedAttempts": 0, "incompleteAttempts": 0,
            "unaccountedGenerations": 0 });
        let snapshot = json!({
            "runtimeStatus": { "phase": "model", "active_run_id": null, "steerable": false,
                "pending_steering_count": 0, "queued_input_count": 0, "run_started_at_ms": null,
                "observation": { "availability": "live" } },
            "audit": { "session_id": "q", "tasks": [], "intent_snapshots": [], "decisions": [],
                "progress_entries": [], "artifacts": [], "delegations": [],
                "generated_at": "2026-01-01T00:00:00Z",
                "events": [
                    event(1, "prompt_received",
                        json!({ "content": "split the work", "message_id": "u1" })),
                    event(2, "tool_call_start", json!({ "tool_call_id": "t1",
                        "tool_name": "delegate",
                        "arguments": "{\"target_agent_id\":\"coder\",\"objective\":\"fix\"}" })),
                    event(3, "tool_call_end", json!({ "tool_call_id": "t1",
                        "tool_name": "delegate", "is_error": false, "result": "{}" })),
                ] },
            "cursor": { "local_seq": 0, "remote_seq_by_source": {} },
            "accounting": { "version": 1, "session": totals.clone(), "cycle": null },
            "delegationUpdates": [],
            "subagentUpdates": [],
            "summary": {
                "usage": { "latestRequest": null, "sessionTotals": null, "partial": false,
                    "requestCount": 0, "contextTokens": null, "contextPosition": null,
                    // `ScopeTotals` of the summary (snake case).
                    "accounting": {
                        "known_subtotal_usd": 0.0, "budget_known_subtotal_usd": 0.0,
                        "components": { "input_usd": 0.0, "output_usd": 0.0,
                            "cache_read_usd": 0.0, "cache_write_usd": 0.0,
                            "cache_write_1h_usd": 0.0 },
                        "priced_attempts": 0, "excluded_attempts": 0,
                        "unresolved_attempts": 0, "incomplete_attempts": 0,
                        "budget_incomplete_attempts": 0, "settled_reasons": [] } },
                "provider": null, "pendingInputs": [],
                "childSessions": [{ "childSessionId": "c1", "delegationId": "d1",
                    "toolCallId": "t1" }] },
        });
        rpc.handle(
            &json!({ "id": load["id"],
                "result": { "_meta": { "querymt/sessionLoadSnapshot.v1": snapshot } } })
            .to_string(),
        );
        cx.run_until_parked();
        settle(cx, window, &pane);

        assert_eq!(shown(cx, &pane).as_deref(), Some("q"));
        let call = pill_call(cx, &pane).expect("the delegate call");
        assert_eq!(call.child_session.as_deref(), Some("c1"), "linked on open");

        click_the_pill(cx, window);
        settle(cx, window, &pane);
        assert_eq!(shown(cx, &pane).as_deref(), Some("c1"));
        assert_eq!(back(cx, &pane), vec!["q".to_string()]);
    }
}
