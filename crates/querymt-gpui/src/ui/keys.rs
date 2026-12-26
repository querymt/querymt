//! Keyboard shortcuts (same set as the desktop app) and the palette.
//!
//! Bindings have no key context: they reach [`QmtApp`]'s root element, which
//! tracks the app focus handle so they work even when no control is focused.
//! Text inputs keep their own bindings (their context is deeper), so Ctrl/Cmd+Z
//! edits text while typing and undoes the workspace elsewhere.
//!
//! Shortcuts (Cmd on macOS, Ctrl elsewhere): N new session, P session
//! switcher (the palette's session scope), Shift+P command palette (its
//! command scope), B sidebar, Shift+B its width, Z / Shift+Z undo / redo, M model picker, T
//! reasoning, 1 to 0 sidebar sessions, F find in the open session, plus and
//! minus the interface size (in both windows). O belongs to the quick panel, which also answers P with its session list.
//!
//! One palette, three scopes picked by the search's first character: none,
//! sessions; `>`, commands (Actions, Slash commands, Go to); `/` or `>/`, the
//! open session's slash commands (see [`scope_of`]).

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::command::{Command, CommandGroup, CommandItem, CommandState};
use gpui_kit::component::input::{IndentInline, MovePageDown, MovePageUp};
use gpui_kit::component::{Icon, IndexPath, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::Deserialize;

use super::kit;
use super::session_pane::Blocked;
use super::text_settings::SIZE_STEP;
use super::{Page, QmtApp, ToggleSidebar};
use crate::session::commands::CommandTraits;
use crate::session::open::SessionKey;
use crate::store::SessionSummary;
use crate::store::prefs::LAUNCH_REASONING;
use crate::theme::{self, Appearance, ThemeId, palette};
use crate::util::workspace_name;
use querymt_agent_session_core::view::{CommandInput, SlashCommandSource};

mod palette;
#[cfg(test)]
mod tests;

use palette::PaletteEntry;
#[cfg(test)]
use palette::{PAGES, PaletteGroup, filter_palette, placeholder, scope_of};
pub(super) use palette::{PaletteTarget, PaletteUi, Scope};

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
        CycleSidebarWidth,
        EnlargeInterface,
        ShrinkInterface,
    ]
);

/// Open the n-th session of the sidebar (0-based; Ctrl/Cmd+0 is the tenth).
#[derive(Clone, PartialEq, Eq, Deserialize, Action)]
#[action(namespace = querymt, no_json)]
pub struct OpenSidebarSession {
    pub index: usize,
}

/// Alt (Option on macOS) with an Enter press: while the agent works, send the
/// composer's message the other way once (Steer <-> Queue), as its send
/// button shows while Alt is held; the selection stays. The composer
/// acts on it only when `shift` / `secondary` are exactly the send keys the
/// user chose (`SendShortcut::is_exactly`), so the shortcut follows the
/// Keybindings setting without rebinding.
#[derive(Clone, PartialEq, Eq, Deserialize, Action)]
#[action(namespace = querymt, no_json)]
pub struct AlternateSend {
    pub shift: bool,
    pub secondary: bool,
}

// Plus is `=` with Shift on many layouts and a key of its own on others. Linux
// names the number pad's keys `add` and `subtract`.
const LARGER_CTRL: [&str; 5] = [
    "ctrl-=",
    "ctrl-+",
    "ctrl-shift-=",
    "ctrl-shift-+",
    "ctrl-add",
];
const LARGER_CMD: [&str; 5] = ["cmd-=", "cmd-+", "cmd-shift-=", "cmd-shift-+", "cmd-add"];
const SMALLER_CTRL: [&str; 2] = ["ctrl--", "ctrl-subtract"];
const SMALLER_CMD: [&str; 2] = ["cmd--", "cmd-subtract"];
const DIGITS_CTRL: [&str; 10] = [
    "ctrl-1", "ctrl-2", "ctrl-3", "ctrl-4", "ctrl-5", "ctrl-6", "ctrl-7", "ctrl-8", "ctrl-9",
    "ctrl-0",
];
const DIGITS_CMD: [&str; 10] = [
    "cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-8", "cmd-9", "cmd-0",
];

#[derive(Clone, Copy)]
pub(crate) enum ListMotion {
    Page { down: bool },
    Home,
    End,
}

/// Capture the input's own actions: even a one-row auto-growing composer
/// consumes them. Leave propagation alone when a control owns the key.
pub(crate) fn page_keys<V: 'static>(
    root: Div,
    cx: &Context<V>,
    focus: &FocusHandle,
    page: fn(&mut V, ListMotion, &mut Window, &mut Context<V>),
) -> Div {
    let focus = focus.clone();
    root.key_context("SessionPaging")
        // Unlike paging, boundary keys never fall back from an editor.
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if event.keystroke.modifiers.modified() || !focus.is_focused(window) {
                return;
            }
            match event.keystroke.key.as_str() {
                "home" => page(this, ListMotion::Home, window, cx),
                "end" => page(this, ListMotion::End, window, cx),
                _ => {}
            }
        }))
        .capture_action(cx.listener(move |this, _: &MovePageUp, window, cx| {
            page(this, ListMotion::Page { down: false }, window, cx)
        }))
        .capture_action(cx.listener(move |this, _: &MovePageDown, window, cx| {
            page(this, ListMotion::Page { down: true }, window, cx)
        }))
}

pub(super) fn page_list(list: &ListState, covered: Pixels, motion: ListMotion) {
    let down = match motion {
        ListMotion::Home => return list.scroll_to(ListOffset::default()),
        ListMotion::End => return list.scroll_to_end(),
        ListMotion::Page { down } => down,
    };
    let visible = (list.viewport_bounds().size.height - covered).max(px(0.));
    // Leave a tenth of the previous page for orientation, even within a tall row.
    list.scroll_by(visible * if down { 0.9 } else { -0.9 });
}

/// Register the app's key bindings. Ctrl on Linux and Windows, Cmd on macOS.
pub fn bind_keys(cx: &mut App) {
    let mac = cx.platform_info().is_mac();
    let k = |cmd: &'static str, ctrl: &'static str| if mac { cmd } else { ctrl };
    let mut bindings = vec![
        KeyBinding::new("pageup", MovePageUp, Some("SessionPaging")),
        KeyBinding::new("pagedown", MovePageDown, Some("SessionPaging")),
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
        KeyBinding::new("cmd-b", ToggleSidebar, None),
        KeyBinding::new(k("cmd-shift-b", "ctrl-shift-b"), CycleSidebarWidth, None),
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
        // Alt plus each send combination; text inputs bind none of these, so
        // they reach the composer (which checks the user's choice).
        KeyBinding::new(
            "alt-enter",
            AlternateSend {
                shift: false,
                secondary: false,
            },
            None,
        ),
        KeyBinding::new(
            "alt-shift-enter",
            AlternateSend {
                shift: true,
                secondary: false,
            },
            None,
        ),
        KeyBinding::new(
            k("alt-cmd-enter", "alt-ctrl-enter"),
            AlternateSend {
                shift: false,
                secondary: true,
            },
            None,
        ),
    ];
    // The browser has its own back/forward, reload and zoom keys: unbound, they
    // reach it (the web canvas only keeps keys the app handles).
    if !cfg!(target_family = "wasm") {
        bindings.extend([
            KeyBinding::new(k("cmd-[", "alt-left"), NavigateBack, None),
            KeyBinding::new(k("cmd-]", "alt-right"), NavigateForward, None),
            KeyBinding::new("f5", RefreshPage, None),
            KeyBinding::new(k("cmd-r", "ctrl-r"), RefreshPage, None),
        ]);
        let (larger, smaller) = if mac {
            (LARGER_CMD, SMALLER_CMD)
        } else {
            (LARGER_CTRL, SMALLER_CTRL)
        };
        bindings.extend(larger.map(|keys| KeyBinding::new(keys, EnlargeInterface, None)));
        bindings.extend(smaller.map(|keys| KeyBinding::new(keys, ShrinkInterface, None)));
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

impl QmtApp {
    /// Attach the shortcut handlers to the root element.
    pub(super) fn on_shortcuts(&self, root: Div, cx: &mut Context<Self>) -> Div {
        let root = root.when(
            matches!(self.page, Page::Session | Page::Sessions),
            |root| {
                page_keys(root, cx, &self.app_focus, |this, motion, window, cx| {
                    if this.overlay_open(cx) {
                        return;
                    }
                    let root_focus = this.app_focus.is_focused(window);
                    match this.page {
                        Page::Sessions
                            if root_focus
                                || this.sessions.query.focus_handle(cx).is_focused(window) =>
                        {
                            page_list(&this.sessions.list.state, px(0.), motion);
                            cx.stop_propagation();
                            cx.notify();
                        }
                        Page::Session => this.pane.update(cx, |pane, cx| {
                            pane.page_transcript(motion, root_focus, window, cx)
                        }),
                        _ => {}
                    }
                })
            },
        );
        // Setup is left only by finishing or skipping it: app shortcuts wait.
        root.on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
            if this.page != Page::Setup {
                this.toggle_sidebar(cx)
            }
        }))
        .on_action(cx.listener(|this, _: &CycleSidebarWidth, window, cx| {
            if this.page != Page::Setup {
                this.cycle_sidebar_width(window, cx)
            }
        }))
        .on_action(cx.listener(|this, _: &EnlargeInterface, window, cx| {
            this.step_interface_size(SIZE_STEP, window, cx)
        }))
        .on_action(cx.listener(|this, _: &ShrinkInterface, window, cx| {
            this.step_interface_size(-SIZE_STEP, window, cx)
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
            if this.page == Page::Session && !this.palette_ui.open {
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
                if let Some((agent, m)) = self.picker_agent(cx).zip(self.start_model(cx))
                    && self.store.read(cx).effort_unused(&agent, &m).is_some()
                {
                    return;
                }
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
            Page::Session => self.pane.update(cx, |pane, cx| pane.cycle_reasoning(cx)),
            _ => {}
        }
    }

    /// Start page with the prompt focused.
    pub(super) fn new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_palette(cx);
        self.go(Page::Start, cx);
        self.start.prompt.update(cx, |s, cx| s.focus(window, cx));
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
}

// How many times the palette's rows were built (tests).
#[cfg(test)]
thread_local! {
    static PALETTE_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
