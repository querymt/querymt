//! The sidebar's session lists as tabs (desktop `RecentSessionRail`, plus
//! what browsers do): a stable order the user arranges by dragging, a right
//! click menu with what can be done to a session, a dot on sessions waiting
//! for the user, and the open list growing as it is scrolled.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::turn_diff::{LEAST_CHAT_W, MIN_W, ResizeDrag, SEPARATOR_W, separator};
use super::{MIN_WINDOW_W, Page, QmtApp, SIDEBAR_W, kit};
use crate::store::SessionSummary;
use crate::store::sidebar::{SideList, tab_key};
use crate::theme::{Palette, palette};
use crate::util::{short_time, workspace_name};

/// Open sessions shown at first and added per page as the list is scrolled
/// (desktop `SESSION_PAGE_SIZE`).
pub(super) const OPEN_PAGE: usize = 20;
/// Pinned sessions shown at first and added per "Show more pinned".
pub(super) const PINNED_PAGE: usize = 5;
/// Rows from the end of the list at which the next page of open sessions
/// loads.
const LOAD_MARGIN: usize = 3;
/// Space between rows of the expanded list, and between tiles of the rail.
const ROW_GAP: f32 = 1.;
const TILE_GAP: f32 = 6.;

const COPIED_SIDE_PATH: &str = "side-menu-path";
const COPIED_SIDE_ID: &str = "side-menu-id";

/// Where a dragged row would land: before or after the row under the
/// pointer, by which half of it the pointer is in (like browser tabs).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct DropTarget {
    list: SideList,
    key: String,
    after: bool,
}

/// What a sidebar row is narrower than the sidebar: its 9px + 8px gutters.
const GUTTERS: f32 = 17.;
/// Room the sidebar leaves the chat, at the default interface size.
const MIN_CHAT_W: f32 = 400.;
/// The page beside the sidebar is at least this wide, in design pixels: the
/// composer's toolbar fits. In a window with less room, a small one at a large
/// interface size, the sidebar is its rail.
const MIN_PAGE_W: f32 = 560.;
/// How much one press of the shortcut widens the sidebar, and the width after
/// which it goes back to the default.
const WIDTH_STEP: f32 = 100.;
const WIDEST_STEP: f32 = SIDEBAR_W + 4. * WIDTH_STEP;

/// What a dragged row looks like: a copy of the row, so it reads as the
/// row itself moving (browser tabs), not as a tooltip.
#[derive(Clone)]
pub(super) enum TabLook {
    /// A tile of the collapsed rail.
    Tile,
    /// A pinned row: icon and title.
    Pinned,
    /// An open-session row: title, then icon, workspace and time.
    Open {
        workspace: SharedString,
        machine: Option<SharedString>,
        time: SharedString,
    },
}

/// The right-click menu of one session.
pub(super) struct SideMenu {
    pub(super) session: SessionSummary,
    /// The list the row is in, for Move to top / bottom.
    list: SideList,
    at: Point<Pixels>,
    /// Why "Fork from last turn" failed; the menu stays open to show it.
    fork_error: Option<String>,
}

pub(super) struct SideUi {
    pub(super) open_limit: usize,
    pub(super) pinned_limit: usize,
    /// The expanded sidebar's session list.
    full: VirtualSide,
    /// The collapsed rail's tiles.
    rail: VirtualSide,
    pub(super) drop_target: Option<DropTarget>,
    pub(super) menu: Option<SideMenu>,
    /// Width of the expanded sidebar in this frame, in design pixels
    /// ([`kit::rpx`]), as it is dragged and saved (`sync_sidebar_width`).
    pub(super) width: f32,
    /// The sidebar is its rail in this frame: collapsed by the user, or for
    /// want of room ([`MIN_PAGE_W`]).
    pub(super) folded: bool,
    /// Width of the window in this frame, in design pixels.
    pub(super) room: f32,
    /// The separator is held.
    pub(super) resize: Option<Resize>,
}

/// A drag of the sidebar's separator: where it was pressed, the width then,
/// and the width it was dragged to; that is saved on release.
#[derive(Clone, Copy)]
pub(super) struct Resize {
    x: Pixels,
    start: f32,
    live: Option<f32>,
}

impl Default for SideUi {
    fn default() -> Self {
        Self {
            open_limit: OPEN_PAGE,
            pinned_limit: PINNED_PAGE,
            full: VirtualSide::default(),
            rail: VirtualSide::default(),
            drop_target: None,
            menu: None,
            width: SIDEBAR_W,
            folded: false,
            room: 0.,
            resize: None,
        }
    }
}

/// One entry of a virtual sidebar list. Session entries index into
/// [`SideRows`].
#[derive(Clone, Copy, PartialEq)]
enum SideItem {
    /// No open sessions: why.
    Empty(&'static str),
    PinnedSection,
    Pinned(usize),
    /// "Show more pinned", with how many are hidden (0: none), and "Show
    /// less" when more than the first page is shown.
    MorePinned {
        hidden: usize,
        less: bool,
    },
    OpenHeader,
    Open(usize),
    /// The rail's tile of `open[ix]` (pinned first there).
    Tile(usize),
    /// More open sessions load as the list is scrolled to here.
    More,
}

/// What the rows of one frame are drawn from.
struct SideRows {
    p: Palette,
    pinned: Vec<SessionSummary>,
    open: Vec<SessionSummary>,
    open_total: usize,
    waiting: HashSet<String>,
    /// `agent/session` of the session open in the transcript.
    current: Option<String>,
    show_pinned: bool,
    catalog_loading: bool,
}

/// A virtualized sidebar list: only the rows in view are built and laid
/// out. Building every loaded row each frame made a long, scrolled list
/// take ~190 ms a frame with 1,500 sessions.
struct VirtualSide {
    state: ListState,
    items: Rc<Vec<SideItem>>,
    sigs: Vec<u64>,
    rows: Option<Rc<SideRows>>,
    /// The interface size the rows were measured at.
    scale: f32,
    /// The scroll handler (loading the next page) is installed.
    hooked: bool,
}

impl Default for VirtualSide {
    fn default() -> Self {
        Self {
            state: ListState::new(0, ListAlignment::Top, px(400.)),
            items: Rc::default(),
            sigs: Vec::new(),
            rows: None,
            scale: 1.,
            hooked: false,
        }
    }
}

impl VirtualSide {
    fn sync(&mut self, items: Vec<SideItem>, rows: SideRows, scale: f32) {
        if std::mem::replace(&mut self.scale, scale) != scale {
            self.state.remeasure();
        }
        // At one interface size the rows have fixed heights: an item's
        // identity is its signature.
        let sigs: Vec<u64> = items
            .iter()
            .map(|item| {
                let mut h = crate::util::FastHasher::default();
                match *item {
                    SideItem::Empty(text) => (0u8, text).hash(&mut h),
                    SideItem::PinnedSection => 1u8.hash(&mut h),
                    SideItem::Pinned(ix) => (2u8, tab_key(&rows.pinned[ix])).hash(&mut h),
                    SideItem::MorePinned { hidden, less } => (3u8, hidden, less).hash(&mut h),
                    SideItem::OpenHeader => 4u8.hash(&mut h),
                    SideItem::Open(ix) => (5u8, tab_key(&rows.open[ix])).hash(&mut h),
                    SideItem::Tile(ix) => (6u8, tab_key(&rows.open[ix])).hash(&mut h),
                    SideItem::More => 7u8.hash(&mut h),
                }
                h.finish()
            })
            .collect();
        kit::sync_list_state(&self.state, &self.sigs, &sigs);
        self.sigs = sigs;
        self.items = Rc::new(items);
        self.rows = Some(Rc::new(rows));
    }
}

/// A quiet group label of the sidebar: small caps in the dim tone.
pub(super) fn section(text: &'static str, p: &Palette) -> Div {
    div()
        .px_2()
        .pt_3()
        .pb_1()
        .text_size(kit::rpx(11.))
        .font_medium()
        .text_color(p.dim)
        .child(text.to_uppercase())
}

/// Where a session runs: its workspace and, on another machine, that
/// machine's name. The workspace leaves the name a part of the line.
fn place(workspace: SharedString, machine: Option<SharedString>) -> Div {
    let Some(machine) = machine else {
        return div().flex_1().min_w_0().truncate().child(workspace);
    };
    let tip = format!("Runs on {machine}");
    h_flex()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .flex_none()
                .max_w(relative(0.6))
                .truncate()
                .child(workspace),
        )
        .child(
            div()
                .id("session-machine")
                .debug_selector(|| "session-machine".into())
                .flex_1()
                .min_w_0()
                .truncate()
                .child(format!("· {machine}"))
                .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx)),
        )
}

/// Tells a fork or a worktree session from the session it was made from.
fn child_mark(s: &SessionSummary, p: &Palette) -> Option<AnyElement> {
    let (icon, label) = super::sessions::child_mark(s)?;
    let selector = format!("child-mark-{}", s.id);
    let icon = div()
        .debug_selector(move || selector)
        .child(kit::icon(icon, 12., p.dim));
    let id = kit::keyed("child-mark", s.id.clone());
    Some(super::sessions::with_tip(id, icon, label))
}

/// A row being dragged, and its picture under the pointer.
#[derive(Clone)]
pub(super) struct DraggedTab {
    list: SideList,
    key: String,
    ix: usize,
    seed: String,
    title: SharedString,
    look: TabLook,
    width: f32,
    p: Palette,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = self.p;
        // Same size and layout as the row, so it stays under the pointer
        // where it was grabbed; see-through, lifted by a shadow.
        let shell = div()
            .rounded(kit::rpx(8.))
            .bg(p.card)
            .border_1()
            .border_color(p.border)
            .shadow_md()
            .opacity(0.88);
        let title = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .child(self.title.clone());
        let shell = shell.debug_selector(|| "tab-drag-preview".into());
        match &self.look {
            TabLook::Tile => shell
                .size(kit::rpx(kit::RAIL_TILE))
                .flex()
                .items_center()
                .justify_center()
                .child(kit::identicon(&self.seed, 30.))
                .into_any_element(),
            TabLook::Pinned => shell
                .w(kit::rpx(self.width))
                .h(kit::rpx(28.))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .text_color(p.text)
                .child(kit::identicon(&self.seed, 14.))
                .child(title)
                .into_any_element(),
            TabLook::Open {
                workspace,
                machine,
                time,
            } => shell
                .w(kit::rpx(self.width))
                .px_2()
                .py_1p5()
                .flex()
                .flex_col()
                .gap_0p5()
                .text_sm()
                .text_color(p.text)
                .child(h_flex().child(title))
                .child(
                    h_flex()
                        .gap_1p5()
                        .text_xs()
                        .text_color(p.dim)
                        .child(kit::identicon(&self.seed, 14.))
                        .child(place(workspace.clone(), machine.clone()))
                        .child(div().flex_none().child(time.clone())),
                )
                .into_any_element(),
        }
    }
}

/// What the sidebar shows.
pub(super) struct Shown {
    pub(super) pinned: Vec<SessionSummary>,
    pub(super) pinned_total: usize,
    pub(super) open: Vec<SessionSummary>,
    pub(super) open_total: usize,
}

/// The first `limit` of `list`, with the current session in place of the
/// last one when it would not be shown (desktop rail).
fn take_keeping(
    mut list: Vec<&SessionSummary>,
    limit: usize,
    current: Option<&str>,
) -> Vec<SessionSummary> {
    if list.len() <= limit {
        return list.into_iter().cloned().collect();
    }
    let current_ix = current.and_then(|key| {
        let key = key.split_once('/')?;
        list.iter()
            .position(|s| (s.agent_id.as_str(), s.id.as_str()) == key)
    });
    let keep = current_ix
        .filter(|ix| *ix >= limit)
        .map(|ix| list.remove(ix));
    list.truncate(limit);
    if let Some(s) = keep
        && limit > 0
    {
        list[limit - 1] = s;
    }
    list.into_iter().cloned().collect()
}

impl QmtApp {
    fn turn_diff_shown(&self, cx: &App) -> bool {
        self.page == Page::Session && self.pane.read(cx).turn_diff_range(cx).is_some()
    }

    /// The widest sidebar that leaves the page its room: what the smallest
    /// window has beside the default sidebar, and enough for the chat (its
    /// composer grows with the text) beside an open turn diff.
    fn max_sidebar_width(&self, window: &Window, cx: &App) -> f32 {
        let diff = self.turn_diff_shown(cx);
        let beside = if diff { SEPARATOR_W + MIN_W } else { 0. };
        let page = (MIN_CHAT_W + beside).max(MIN_WINDOW_W - SIDEBAR_W - 1.);
        ((f32::from(window.viewport_size().width) - 1.) / kit::rem_scale(cx) - page).max(SIDEBAR_W)
    }

    /// Set the expanded sidebar's width for this frame: dragged, remembered
    /// or the default, as far as the window has room. What is remembered stays,
    /// so a window that grows again gets it back.
    pub(super) fn sync_sidebar_width(&mut self, window: &Window, cx: &App) {
        self.side.width = (self.side.resize.and_then(|r| r.live))
            .or(self.store.read(cx).prefs().widths.sidebar_width)
            .unwrap_or(SIDEBAR_W)
            .clamp(SIDEBAR_W, self.max_sidebar_width(window, cx));
        let room = f32::from(window.viewport_size().width) / kit::rem_scale(cx);
        let page = if self.turn_diff_shown(cx) {
            LEAST_CHAT_W + SEPARATOR_W + MIN_W
        } else {
            MIN_PAGE_W
        };
        self.side.room = room;
        self.side.folded =
            self.store.read(cx).prefs().sidebar_collapsed || room < SIDEBAR_W + 1. + page;
    }

    fn save_sidebar_width(&mut self, width: Option<f32>, cx: &mut Context<Self>) {
        self.store.update(cx, |s, cx| {
            s.update_prefs(|p| p.widths.sidebar_width = width.map(f32::round), cx)
        });
    }

    /// Widen the sidebar by a step; after the last step that fits, go back to
    /// the default width.
    pub(super) fn cycle_sidebar_width(&mut self, window: &Window, cx: &mut Context<Self>) {
        let next = self.side.width + WIDTH_STEP;
        let fits = next <= self.max_sidebar_width(window, cx).min(WIDEST_STEP);
        if !self.side.folded && (fits || self.side.width > SIDEBAR_W) {
            self.save_sidebar_width(fits.then_some(next), cx);
        }
    }

    fn finish_sidebar_resize(&mut self, cx: &mut Context<Self>) {
        if let Some(Resize { start, live, .. }) = self.side.resize.take()
            && live.is_some_and(|live| live != start)
        {
            self.save_sidebar_width(live, cx);
        }
        cx.notify();
    }

    /// The hairline right of the expanded sidebar: dragging it resizes the
    /// sidebar, a double click brings the default width back.
    pub(super) fn sidebar_separator(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let line = separator("sidebar-separator", self.side.resize.is_some(), p)
            .absolute()
            .top_0()
            .left(px(0.5) - kit::ui_px(cx, SEPARATOR_W / 2.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    if ev.click_count == 2 {
                        this.save_sidebar_width(None, cx);
                        return;
                    }
                    this.side.resize = Some(Resize {
                        x: ev.position.x,
                        start: this.side.width,
                        live: None,
                    });
                    cx.notify();
                }),
            )
            .on_drag_move(
                cx.listener(|this, ev: &DragMoveEvent<ResizeDrag>, window, cx| {
                    let max = this.max_sidebar_width(window, cx);
                    if let Some(resize) = &mut this.side.resize {
                        let moved = f32::from(ev.event.position.x - resize.x) / kit::rem_scale(cx);
                        let wanted = resize.start + moved;
                        resize.live = Some(wanted.clamp(SIDEBAR_W, max));
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.finish_sidebar_resize(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.side.resize.is_some() {
                        this.finish_sidebar_resize(cx);
                    }
                }),
            );
        div().relative().flex_none().w(px(1.)).h_full().child(line)
    }

    /// `agent/session` of the session open in the transcript.
    fn current_tab(&self, cx: &App) -> Option<String> {
        (self.page == Page::Session)
            .then(|| self.main_view(cx))
            .flatten()
            .map(|v| format!("{}/{}", v.agent_id, v.session_id))
    }

    /// The sidebar's sessions as shown: expanded, pinned then open within
    /// their limits; collapsed, all pinned then the same open rows, in one
    /// list (the rail has no "Show more pinned").
    pub(super) fn sidebar_shown(&self, cx: &App) -> Shown {
        let store = self.store.read(cx);
        let current = self.current_tab(cx);
        let pinned = store.sidebar_sessions(SideList::Pinned);
        let open = store.sidebar_sessions(SideList::Open);
        let (pinned_total, open_total) = (pinned.len(), open.len());
        if self.side.folded {
            let mut rail: Vec<SessionSummary> = pinned.into_iter().cloned().collect();
            rail.extend(take_keeping(open, self.side.open_limit, current.as_deref()));
            return Shown {
                pinned: Vec::new(),
                pinned_total,
                open: rail,
                open_total,
            };
        }
        Shown {
            pinned: take_keeping(pinned, self.side.pinned_limit, current.as_deref()),
            pinned_total,
            open: take_keeping(open, self.side.open_limit, current.as_deref()),
            open_total,
        }
    }

    /// Show the next page of open sessions: the list (expanded or the rail)
    /// was scrolled near its end (desktop `loadNearBottom`).
    fn sidebar_grow(&mut self, cx: &mut Context<Self>) {
        let total = self.store.read(cx).sidebar_sessions(SideList::Open).len();
        if self.side.open_limit < total {
            self.side.open_limit += OPEN_PAGE;
            cx.notify();
        }
    }

    /// The virtual list of the expanded sidebar (`rail` false) or of the
    /// collapsed rail. Without pinned sessions the expanded list's "Open
    /// sessions" header is not part of it: see [`Self::open_header`].
    pub(super) fn side_list(
        &mut self,
        rail: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Shown {
            pinned,
            pinned_total,
            open,
            open_total,
        } = self.sidebar_shown(cx);
        let store = self.store.read(cx);
        let show_pinned = store.prefs().show_pinned_sidebar;
        let empty_text = {
            let any_connecting = store.configs().iter().any(|c| {
                store.state(&c.id) == crate::store::ConnState::Connecting
                    || store
                        .runtime(&c.id)
                        .is_some_and(|r| r.is_connected() && !r.catalog.sessions_loaded)
            });
            if any_connecting {
                "Loading sessions…"
            } else if store.connected_ids().is_empty() {
                "Connect an agent to see sessions."
            } else {
                "No open sessions."
            }
        };
        let rows = SideRows {
            p: *palette(cx),
            open_total,
            waiting: store.sessions_waiting(),
            current: self.current_tab(cx),
            show_pinned,
            catalog_loading: self.catalog_loading(cx),
            pinned,
            open,
        };
        let mut items = Vec::new();
        let more = if rail {
            items.extend((0..rows.open.len()).map(SideItem::Tile));
            rows.open.len() < pinned_total + open_total
        } else {
            if rows.open.is_empty() {
                items.push(SideItem::Empty(empty_text));
            }
            if show_pinned && !rows.pinned.is_empty() {
                items.push(SideItem::PinnedSection);
                items.extend((0..rows.pinned.len()).map(SideItem::Pinned));
                let hidden = pinned_total.saturating_sub(rows.pinned.len());
                let less = rows.pinned.len() > PINNED_PAGE;
                if hidden > 0 || less {
                    items.push(SideItem::MorePinned { hidden, less });
                }
                items.push(SideItem::OpenHeader);
            }
            items.extend((0..rows.open.len()).map(SideItem::Open));
            rows.open.len() < open_total
        };
        if more {
            items.push(SideItem::More);
        }
        let side = if rail {
            &mut self.side.rail
        } else {
            &mut self.side.full
        };
        side.sync(items, rows, kit::rem_scale(cx));
        if !side.hooked {
            side.hooked = true;
            let weak = cx.entity().downgrade();
            side.state.set_scroll_handler(move |ev, _, cx| {
                if ev.visible_range.end + LOAD_MARGIN >= ev.count {
                    let _ = weak.update(cx, |this, cx| this.sidebar_grow(cx));
                }
            });
        }
        // A list that doesn't fill its space can't be scrolled, so the
        // handler never fires: load on while its end is in view.
        let count = side.state.item_count();
        if more && count > 0 && side.state.item_is_below_viewport(count - 1) == Some(false) {
            cx.on_next_frame(window, |this, _, cx| this.sidebar_grow(cx));
        }
        let render = cx.processor(move |this: &mut Self, ix: usize, _, cx| {
            this.render_side_item(rail, ix, cx)
        });
        list(side.state.clone(), move |ix, window, cx| {
            render(ix, window, cx)
        })
        .flex_1()
        .min_h_0()
        .w_full()
        .into_any_element()
    }

    /// Of the expanded list as last synced: whether it shows the pinned
    /// group (and so its own \"Open sessions\" header), and the open total.
    pub(super) fn side_header_info(&self) -> (bool, usize) {
        let full = &self.side.full;
        let pinned = full.items.contains(&SideItem::PinnedSection);
        (pinned, full.rows.as_ref().map_or(0, |r| r.open_total))
    }

    /// Older catalog pages are still arriving after the first was shown.
    pub(super) fn catalog_loading(&self, cx: &App) -> bool {
        let store = self.store.read(cx);
        store.configs().iter().any(|c| {
            store
                .runtime(&c.id)
                .is_some_and(|r| r.is_connected() && r.catalog.catalog_loading)
        })
    }

    /// "Open sessions" doubles as a link to the full list; the count on the
    /// right tells how many there are.
    pub(super) fn open_header(
        &self,
        catalog_loading: bool,
        open_total: usize,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = *p;
        h_flex()
            .id("sidebar-open-header")
            .cursor_pointer()
            .child(section("Open sessions", &p).flex_1())
            .when(catalog_loading, |el| {
                el.child(
                    div()
                        .id("sidebar-catalog-loading")
                        .pt_3()
                        .pb_1()
                        .pr_1()
                        .child(kit::spinner("sidebar-catalog-spinner", 11., p.dim))
                        .tooltip(|window, cx| {
                            kit::wrap_tip("Loading older sessions…").build(window, cx)
                        }),
                )
            })
            .when(open_total > 0, |el| {
                el.child(
                    div()
                        .pt_3()
                        .pb_1()
                        .pr_2()
                        .text_size(kit::rpx(11.))
                        .text_color(p.dim)
                        .child(open_total.to_string()),
                )
            })
            .on_click(cx.listener(|this, _, _, cx| this.go(Page::Sessions, cx)))
    }

    /// Item `ix` of the expanded list or of the rail, as last synced.
    fn render_side_item(&mut self, rail: bool, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let side = if rail {
            &self.side.rail
        } else {
            &self.side.full
        };
        let (Some(item), Some(rows)) = (side.items.get(ix).copied(), side.rows.clone()) else {
            return div().into_any_element();
        };
        let p = rows.p;
        let gap = if rail { TILE_GAP } else { ROW_GAP };
        let body = match item {
            SideItem::Empty(text) => div()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(p.dim)
                .child(text)
                .into_any_element(),
            SideItem::PinnedSection => section("Pinned", &p).into_any_element(),
            SideItem::Pinned(i) => self.pinned_row(i, &rows, cx).into_any_element(),
            SideItem::MorePinned { hidden, less } => {
                let button = |id: &'static str, label: String| {
                    div()
                        .id(id)
                        .debug_selector(move || id.into())
                        .px_2()
                        .py_1()
                        .rounded(kit::rpx(8.))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(p.dim)
                        .hover(move |s| s.bg(p.card_hover).text_color(p.muted))
                        .child(label)
                };
                h_flex()
                    .when(hidden > 0, |row| {
                        row.child(
                            button(
                                "sidebar-more-pinned",
                                format!("Show more pinned ({hidden})"),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.side.pinned_limit += PINNED_PAGE;
                                cx.notify();
                            })),
                        )
                    })
                    // Back to the first page.
                    .when(less, |row| {
                        row.child(
                            button("sidebar-less-pinned", "Show less".into())
                                .ml_auto()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.side.pinned_limit = PINNED_PAGE;
                                    cx.notify();
                                })),
                        )
                    })
                    .into_any_element()
            }
            SideItem::OpenHeader => self
                .open_header(rows.catalog_loading, rows.open_total, &p, cx)
                .into_any_element(),
            // Found by `open-session|<id>` in test builds (the film harness).
            SideItem::Open(i) => super::mesh::findable(self.open_row(i, &rows, cx)),
            SideItem::Tile(i) => self.rail_tile(i, &rows, cx).into_any_element(),
            SideItem::More => h_flex()
                .justify_center()
                .py_2()
                .child(kit::spinner(
                    if rail {
                        "rail-more-open"
                    } else {
                        "sidebar-more-open"
                    },
                    12.,
                    p.dim,
                ))
                .into_any_element(),
        };
        // The gap is the row's own bottom padding: list rows can't have one
        // between them.
        div()
            .w_full()
            .pb(kit::rpx(gap))
            .when(rail, |el| el.flex().justify_center())
            .child(body)
            .into_any_element()
    }

    fn pinned_row(&self, ix: usize, rows: &SideRows, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = rows.p;
        let s = &rows.pinned[ix];
        let hover_bg = p.card_hover;
        let key = tab_key(s);
        let current = rows.current.as_deref() == Some(key.as_str());
        let group = SharedString::from(format!("pinned-session-title-{}", s.id));
        // The current row gets the rail's quiet neutral fill, not the
        // accent tint.
        let background = if current { p.bg.blend(p.card) } else { p.bg };
        let row = h_flex()
            .id(kit::keyed("pinned-session", s.id.clone()))
            .group(group.clone())
            .gap_2()
            .px_2()
            .h(kit::rpx(28.))
            .rounded(kit::rpx(8.))
            .text_color(if current { p.text } else { p.muted })
            .when(current, |el| el.bg(background))
            .when(!current, |el| el.hover(move |el| el.bg(hover_bg)))
            .cursor_pointer()
            .child(kit::identicon(&s.id, 14.))
            .child(kit::fading_title(
                s.display_title(),
                group,
                background,
                if current {
                    background
                } else {
                    p.bg.blend(hover_bg)
                },
            ))
            .children(super::session_titles::pending_mark(
                self.store.read(cx),
                &s.agent_id,
                &s.id,
                "pinned-title-pending",
                p.dim,
            ))
            .children(child_mark(s, &p))
            .when(rows.waiting.contains(&key), |el| {
                el.child(waiting_dot(&s.id, &p))
            })
            .when(s.running(), |el| {
                el.child(kit::spinner(
                    kit::keyed("pin-spin", s.id.clone()),
                    12.,
                    p.success,
                ))
            });
        let s2 = s.clone();
        self.tab_row(
            row,
            SideList::Pinned,
            ix,
            rows.pinned.len(),
            s,
            TabLook::Pinned,
            ROW_GAP,
            &p,
            cx,
        )
        .on_click(cx.listener(move |this, _, _, cx| this.open_summary(&s2, cx)))
    }

    fn open_row(&self, ix: usize, rows: &SideRows, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = rows.p;
        let s = &rows.open[ix];
        let hover_bg = p.card_hover;
        let key = tab_key(s);
        let current = rows.current.as_deref() == Some(key.as_str());
        let group = SharedString::from(format!("open-session-title-{}", s.id));
        let workspace = SharedString::from(workspace_name(&s.cwd));
        let machine = s.remote.as_ref().map(|owner| {
            let name = self.store.read(cx).machine_name(&s.agent_id, owner);
            SharedString::from(name)
        });
        // Same quiet fill as the rail's current tile.
        let background = if current { p.bg.blend(p.card) } else { p.bg };
        let row = v_flex()
            .id(kit::keyed("open-session", s.id.clone()))
            .group(group.clone())
            .cursor_pointer()
            .px_2()
            .py_1p5()
            .gap_0p5()
            .rounded(kit::rpx(8.))
            .when(current, |el| el.bg(background))
            .when(!current, |el| el.hover(move |el| el.bg(hover_bg)))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        kit::fading_title(
                            s.display_title(),
                            group,
                            background,
                            if current {
                                background
                            } else {
                                p.bg.blend(hover_bg)
                            },
                        )
                        .text_color(if current { p.text } else { p.muted })
                        .when(current, |el| el.font_medium()),
                    )
                    .children(super::session_titles::pending_mark(
                        self.store.read(cx),
                        &s.agent_id,
                        &s.id,
                        "open-title-pending",
                        p.dim,
                    ))
                    .when(rows.waiting.contains(&key), |el| {
                        el.child(waiting_dot(&s.id, &p))
                    })
                    .when(s.running(), |el| {
                        el.child(kit::spinner(
                            kit::keyed("sb-spin", s.id.clone()),
                            13.,
                            p.success,
                        ))
                    }),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .text_xs()
                    .text_color(p.dim)
                    .child(kit::identicon(&s.id, 14.))
                    .children(child_mark(s, &p))
                    .child(place(workspace.clone(), machine.clone()))
                    .child(
                        div()
                            .flex_none()
                            .debug_selector(|| "session-time".into())
                            .child(short_time(&s.updated_at)),
                    ),
            );
        let s2 = s.clone();
        self.tab_row(
            row,
            SideList::Open,
            ix,
            rows.open.len(),
            s,
            TabLook::Open {
                workspace,
                machine,
                time: short_time(&s.updated_at).into(),
            },
            ROW_GAP,
            &p,
            cx,
        )
        .on_click(cx.listener(move |this, _, _, cx| this.open_summary(&s2, cx)))
    }

    fn rail_tile(&self, ix: usize, rows: &SideRows, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = rows.p;
        let s = &rows.open[ix];
        let key = tab_key(s);
        let current = rows.current.as_deref() == Some(key.as_str());
        let is_waiting = rows.waiting.contains(&key);
        let title = format!(
            "{}\n{}{}{}",
            s.display_title(),
            super::sessions::child_mark(s)
                .map_or(String::new(), |(_, label)| format!("{label} · ")),
            workspace_name(&s.cwd),
            if is_waiting { "\nWaiting for you" } else { "" }
        );
        let list = if s.pinned && rows.show_pinned {
            SideList::Pinned
        } else {
            SideList::Open
        };
        let tile = kit::rail_button(
            SharedString::from(format!("rail-session-{}-{}", s.agent_id, s.id)),
            current,
            &p,
        )
        .tooltip(move |window, cx| kit::wrap_tip(title.clone()).build(window, cx))
        .child(kit::identicon(&s.id, 30.))
        .when(s.running(), |el| {
            el.child(
                div()
                    .absolute()
                    .top(kit::rpx(-1.))
                    .right(kit::rpx(-1.))
                    .p_0p5()
                    .rounded_full()
                    .bg(p.bg)
                    .child(kit::spinner(
                        kit::keyed("rail-spin", s.id.clone()),
                        10.,
                        p.success,
                    )),
            )
        })
        .when(is_waiting, |el| {
            el.child(
                div()
                    .absolute()
                    .bottom(kit::rpx(1.))
                    .right(kit::rpx(1.))
                    .p(kit::rpx(1.5))
                    .rounded_full()
                    .bg(p.bg)
                    .child(waiting_dot(&s.id, &p)),
            )
        });
        let s2 = s.clone();
        self.tab_row(
            tile,
            list,
            ix,
            rows.open.len(),
            s,
            TabLook::Tile,
            TILE_GAP,
            &p,
            cx,
        )
        .on_click(cx.listener(move |this, _, _, cx| this.open_summary(&s2, cx)))
    }

    /// Make `row` a tab of `list`: draggable within it, a drop target
    /// showing where the dragged row would land, and a right-click menu.
    /// `gap`: space between this list's rows; the drop line sits in it.
    /// `len`: rows in the list, so the line at either end stays inside it.
    #[expect(
        clippy::too_many_arguments,
        reason = "debt: group the parameters into a view struct (ARGUMENT_DEBT in source_budget_tests.rs)"
    )]
    pub(super) fn tab_row(
        &self,
        row: Stateful<Div>,
        list: SideList,
        ix: usize,
        len: usize,
        s: &SessionSummary,
        look: TabLook,
        gap: f32,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let key = tab_key(s);
        let marker = self
            .side
            .drop_target
            .as_ref()
            .filter(|t| t.list == list && t.key == key)
            .map(|t| t.after);
        let dragged = DraggedTab {
            list,
            key: key.clone(),
            ix,
            seed: s.id.clone(),
            title: s.display_title().into(),
            look,
            width: self.side.width - GUTTERS,
            p: *p,
        };
        let k_move = key.clone();
        let menu_s = s.clone();
        let selector = format!("tab-{key}");
        row.relative()
            .debug_selector(move || selector)
            .on_drag(dragged, |d, _, _, cx| cx.new(|_| d.clone()))
            .on_drag_move(
                cx.listener(move |this, ev: &DragMoveEvent<DraggedTab>, _, cx| {
                    // Every row hears every move: the one under the pointer
                    // places the line; the others clear their own.
                    let target = if ev.bounds.contains(&ev.event.position) {
                        let d = ev.drag(cx);
                        let after = ev.event.position.y > ev.bounds.center().y;
                        // Next to itself, the row would not move: no line.
                        let stays = d.key == k_move
                            || (after && ix + 1 == d.ix)
                            || (!after && d.ix + 1 == ix);
                        (d.list == list && !stays).then(|| DropTarget {
                            list,
                            key: k_move.clone(),
                            after,
                        })
                    } else if this
                        .side
                        .drop_target
                        .as_ref()
                        .is_some_and(|t| t.list == list && t.key == k_move)
                    {
                        None
                    } else {
                        return;
                    };
                    if this.side.drop_target != target {
                        this.side.drop_target = target;
                        cx.notify();
                    }
                }),
            )
            // The drop goes where the line shows.
            .on_drop(cx.listener(move |this, d: &DraggedTab, _, cx| {
                if let Some(t) = this.side.drop_target.take()
                    && t.list == d.list
                {
                    let from = d.key.clone();
                    this.store.update(cx, |s, cx| {
                        s.move_sidebar_session(t.list, &from, &t.key, t.after, cx)
                    });
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.pane
                        .update(cx, |pane, _| pane.chrome.menu_open = false);
                    this.side.menu = Some(SideMenu {
                        session: menu_s.clone(),
                        list,
                        at: ev.position,
                        fork_error: None,
                    });
                    cx.notify();
                }),
            )
            .when_some(marker, |el, after| {
                // At the ends the gap may be the scroll edge, which would
                // clip the line: it goes just inside the row instead.
                let end = if after { ix + 1 == len } else { ix == 0 };
                el.child(drop_line(after, if end { None } else { Some(gap) }, p))
            })
    }

    /// "Fork from last turn": fork the menu's session at its last stored
    /// message and open the fork. The menu shows progress, then closes; a
    /// failure stays in it.
    fn fork_from_menu(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.side.menu.as_mut() else {
            return;
        };
        let s = menu.session.clone();
        let Some(task) = self
            .store
            .update(cx, |st, cx| st.fork_session_latest(&s, cx))
        else {
            if let Some(menu) = self.side.menu.as_mut() {
                menu.fork_error = Some("This session can't be forked right now.".into());
            }
            cx.notify();
            return;
        };
        menu.fork_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let same = |m: &SideMenu| m.session.agent_id == s.agent_id && m.session.id == s.id;
                match result {
                    Ok(fork_id) => {
                        if this.side.menu.as_ref().is_some_and(same) {
                            this.side.menu = None;
                        }
                        let title = format!("Fork of {}", s.display_title());
                        this.open_session(&s.agent_id, &fork_id, &s.cwd, &title, cx);
                    }
                    Err(err) => {
                        if let Some(menu) = this.side.menu.as_mut().filter(|m| same(m)) {
                            menu.fork_error = Some(err);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The right-click menu of a sidebar session (the actions of the
    /// session's own menu, Fork, Move, and Delete).
    pub(super) fn render_side_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.side.menu.as_ref()?;
        let p = *palette(cx);
        let s = menu.session.clone();
        let (list, fork_error) = (menu.list, menu.fork_error.clone());
        let key = tab_key(&s);
        let (can_fork, forking, place) = {
            let store = self.store.read(cx);
            let supported = store
                .runtime(&s.agent_id)
                .is_some_and(|r| r.catalog.can_fork_sessions)
                && s.remote.is_none();
            (
                supported,
                store.fork_pending_for(&s.agent_id),
                store.sidebar_place(list, &key),
            )
        };
        let fork_ready = can_fork && !forking && !s.running();
        let (up, down) = place.map_or((false, false), |(ix, n)| (ix > 0, ix + 1 < n));
        let (can_pin, can_lifecycle, can_delete) = {
            let rt = self.store.read(cx).runtime(&s.agent_id);
            let local = s.remote.is_none();
            (
                rt.is_some_and(|r| r.can_pin()) && s.users_own() && local,
                rt.is_some_and(|r| r.can_set_lifecycle())
                    && s.lifecycle_known
                    && s.remote.as_ref().is_none_or(|r| r.connected),
                rt.is_some_and(|r| r.is_connected() && r.catalog.can_delete_sessions) && local,
            )
        };
        let rows = v_flex()
            .child(
                div()
                    .px_2()
                    .pt_1()
                    .pb_1p5()
                    .text_xs()
                    .text_color(p.dim)
                    .truncate()
                    .child(s.display_title()),
            )
            .children(
                super::session_titles::TitleMenuRow::new(
                    &self.store,
                    crate::session::open::SessionKey::new(&s.agent_id, &s.id),
                    s.remote.is_none(),
                    cx,
                )
                .map(|row| row.panel(|app| app.side.menu = None, cx)),
            )
            .when(can_pin, |el| el.child(side_pin_item(&s, &p, cx)))
            .when(can_lifecycle, |el| {
                let (resolve, archive) = side_lifecycle_items(&s, &p, cx);
                el.child(resolve).child(archive)
            })
            .when(can_pin || can_lifecycle, |el| el.child(side_rule(&p)))
            .when(can_fork, |el| {
                el.child(side_fork_item(forking, fork_ready, &p, cx))
                    .when_some(fork_error, |el, error| el.child(side_fork_error(error, &p)))
            })
            .when(up, |el| {
                el.child(side_move_item(true, list, key.clone(), &p, cx))
            })
            .when(down, |el| {
                el.child(side_move_item(false, list, key.clone(), &p, cx))
            })
            .when(can_fork || up || down, |el| el.child(side_rule(&p)))
            // Like the session menu: copy items stay open and read "Copied".
            .when(!s.cwd.is_empty(), |el| {
                el.child(self.side_copy_path_item(&s, &p, cx))
            })
            .child(self.side_copy_id_item(&s, &p, cx))
            .when(can_delete, |el| {
                el.child(side_rule(&p)).child(side_delete_item(&s, &p, cx))
            });
        // Longer than the window (a short one at a large interface size): the
        // rows scroll. The frame does not, as a scrolling element leaves the
        // mouse on its border, where the menu opens, to what is behind it.
        let margin = kit::ui_px(cx, 8.);
        let inset = window.client_inset().unwrap_or(px(0.));
        let around = (margin + inset) * 2. + kit::ui_px(cx, 8.) + px(1.) * 2.;
        let rows = div()
            // Each session's menu starts at its top.
            .id(kit::keyed("side-menu-rows", key))
            .max_h(window.viewport_size().height - around)
            .overflow_y_scroll()
            .child(rows);
        let panel = div()
            .id("side-menu")
            .debug_selector(|| "side-menu".into())
            .w(kit::rpx(220.))
            .p_1()
            .rounded(kit::rpx(12.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.side.menu = None;
                cx.notify();
            }))
            .child(self.smooth_scroll.region("side-menu", rows));
        Some(
            deferred(
                anchored()
                    .position(menu.at)
                    .snap_to_window_with_margin(margin)
                    .child(panel),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }

    fn side_copy_path_item(
        &self,
        s: &SessionSummary,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let cwd = s.cwd.clone();
        let done = self.copied.as_deref() == Some(COPIED_SIDE_PATH);
        side_item(
            "side-copy-path",
            if done {
                IconName::Check
            } else {
                IconName::FolderOpen
            },
            if done { "Copied" } else { "Copy project path" },
            p,
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(cwd.clone()));
            this.flash_copied(COPIED_SIDE_PATH.into(), cx);
        }))
    }

    fn side_copy_id_item(
        &self,
        s: &SessionSummary,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let sid = s.id.clone();
        let done = self.copied.as_deref() == Some(COPIED_SIDE_ID);
        side_item(
            "side-copy-id",
            if done {
                IconName::Check
            } else {
                IconName::FingerprintPattern
            },
            if done { "Copied" } else { "Copy session ID" },
            p,
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(sid.clone()));
            this.flash_copied(COPIED_SIDE_ID.into(), cx);
        }))
    }
}

/// Where the dragged row will go: a line in the gap between two rows, with
/// a ring at its start (browser tab strips). Without a `gap`, along the
/// row's own edge.
fn drop_line(after: bool, gap: Option<f32>, p: &Palette) -> Div {
    const H: f32 = 8.;
    let edge = kit::rpx(gap.map_or(0., |gap| -(gap / 2.) - H / 2.));
    let color = p.muted;
    h_flex()
        .debug_selector(|| "tab-drop-line".into())
        .absolute()
        .left_0()
        .right_0()
        .h(kit::rpx(H))
        .map(|m| if after { m.bottom(edge) } else { m.top(edge) })
        .child(
            div()
                .flex_none()
                .size(kit::rpx(H))
                .rounded_full()
                .border(kit::rpx(1.5))
                .border_color(color)
                .bg(p.bg),
        )
        .child(div().flex_1().h(kit::rpx(1.5)).bg(color))
}

/// One item of the sidebar session menu.
fn side_item(id: &'static str, icon: IconName, label: &str, p: &Palette) -> Stateful<Div> {
    kit::menu_item(id, icon, label.to_string(), p).debug_selector(move || id.into())
}

/// The divider between groups of the menu.
fn side_rule(p: &Palette) -> Div {
    div().my_1().child(kit::divider(p))
}

fn side_pin_item(s: &SessionSummary, p: &Palette, cx: &mut Context<QmtApp>) -> Stateful<Div> {
    let (agent, id, pinned) = (s.agent_id.clone(), s.id.clone(), s.pinned);
    side_item(
        "side-pin",
        if pinned {
            IconName::PinOff
        } else {
            IconName::Pin
        },
        if pinned { "Unpin" } else { "Pin" },
        p,
    )
    .on_click(cx.listener(move |this, _, _, cx| {
        this.side.menu = None;
        this.store
            .update(cx, |st, cx| st.set_pinned(&agent, &id, !pinned, cx));
    }))
}

/// Mark resolved / Reopen, and Archive / Unarchive.
fn side_lifecycle_items(
    s: &SessionSummary,
    p: &Palette,
    cx: &mut Context<QmtApp>,
) -> (Stateful<Div>, Stateful<Div>) {
    let (resolved, archived) = (s.resolved, s.archived);
    let (a2, s2) = (s.agent_id.clone(), s.id.clone());
    let (a3, s3) = (s.agent_id.clone(), s.id.clone());
    let resolve = side_item(
        "side-resolve",
        if resolved {
            IconName::RotateCcw
        } else {
            IconName::CircleCheck
        },
        if resolved { "Reopen" } else { "Mark resolved" },
        p,
    )
    .on_click(cx.listener(move |this, _, _, cx| {
        this.side.menu = None;
        this.store.update(cx, |st, cx| {
            st.set_lifecycle(&a2, &s2, Some(!resolved), None, cx)
        });
    }));
    let archive = side_item(
        "side-archive",
        if archived {
            IconName::ArchiveRestore
        } else {
            IconName::Archive
        },
        if archived { "Unarchive" } else { "Archive" },
        p,
    )
    .on_click(cx.listener(move |this, _, _, cx| {
        this.side.menu = None;
        this.store.update(cx, |st, cx| {
            st.set_lifecycle(&a3, &s3, None, Some(!archived), cx)
        });
    }));
    (resolve, archive)
}

fn side_fork_item(
    forking: bool,
    fork_ready: bool,
    p: &Palette,
    cx: &mut Context<QmtApp>,
) -> Stateful<Div> {
    side_item(
        "side-fork",
        IconName::GitFork,
        if forking {
            "Forking…"
        } else {
            "Fork from last turn"
        },
        p,
    )
    .when(forking, |el| {
        el.child(
            div()
                .debug_selector(|| "side-fork-spin".into())
                .ml_auto()
                .child(kit::spinner("side-fork-spin", 12., p.dim)),
        )
    })
    // Mid-turn the last message is not a turn's end.
    .when(!fork_ready, |el| el.opacity(0.5).cursor_default())
    .when(fork_ready, |el| {
        el.on_click(cx.listener(|this, _, _, cx| this.fork_from_menu(cx)))
    })
}

/// Why forking failed; the menu stays open to show it.
fn side_fork_error(error: String, p: &Palette) -> Div {
    h_flex()
        .debug_selector(|| "side-fork-error".into())
        .px_2()
        .pb_1()
        .gap_1p5()
        .items_start()
        .text_xs()
        .text_color(p.danger)
        .child(kit::icon(IconName::TriangleAlert, 12., p.danger))
        .child(div().flex_1().min_w_0().whitespace_normal().child(error))
}

/// Move to top, or to bottom.
fn side_move_item(
    top: bool,
    list: SideList,
    key: String,
    p: &Palette,
    cx: &mut Context<QmtApp>,
) -> Stateful<Div> {
    let item = if top {
        side_item("side-move-top", IconName::ArrowUpToLine, "Move to top", p)
    } else {
        side_item(
            "side-move-bottom",
            IconName::ArrowDownToLine,
            "Move to bottom",
            p,
        )
    };
    item.on_click(cx.listener(move |this, _, _, cx| {
        this.side.menu = None;
        this.store.update(cx, |st, cx| {
            st.move_sidebar_session_to_end(list, &key, top, cx)
        });
    }))
}

fn side_delete_item(s: &SessionSummary, p: &Palette, cx: &mut Context<QmtApp>) -> Stateful<Div> {
    let s = s.clone();
    danger_item("side-delete", IconName::Trash, "Delete session…", p).on_click(cx.listener(
        move |this, _, _, cx| {
            this.side.menu = None;
            this.sessions.confirm_delete = Some(s.clone());
            cx.notify();
        },
    ))
}

/// [`kit::menu_item`] in the destructive tone.
fn danger_item(
    id: &'static str,
    name: IconName,
    label: &'static str,
    p: &Palette,
) -> Stateful<Div> {
    let hover = p.danger.opacity(0.1);
    h_flex()
        .id(id)
        .debug_selector(move || id.into())
        .w_full()
        .h(kit::rpx(28.))
        .px_2()
        .gap_2()
        .rounded(kit::rpx(6.))
        .cursor_pointer()
        .text_sm()
        .text_color(p.danger)
        .hover(move |s| s.bg(hover))
        .child(kit::icon(name, 14., p.danger))
        .child(div().min_w_0().truncate().child(label))
}

/// Dot on a session waiting for the user (a permission or a question).
pub(super) fn waiting_dot(session_id: &str, p: &Palette) -> Stateful<Div> {
    let selector = format!("wait-{session_id}");
    div()
        .id(kit::keyed("wait", session_id.to_string()))
        .debug_selector(move || selector)
        .flex_none()
        .size(kit::rpx(7.))
        .rounded_full()
        .bg(p.accent)
        .tooltip(|window, cx| kit::wrap_tip("Waiting for you").build(window, cx))
}

#[cfg(test)]
mod tests {
    use super::take_keeping;
    use crate::store::SessionSummary;

    fn s(id: &str) -> SessionSummary {
        SessionSummary {
            agent_id: "a".into(),
            id: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_current_session_stays_in_view() {
        let owned: Vec<SessionSummary> = ["1", "2", "3", "4"].map(s).to_vec();
        let list: Vec<&SessionSummary> = owned.iter().collect();
        let ids = |v: Vec<SessionSummary>| v.into_iter().map(|s| s.id).collect::<Vec<_>>();
        assert_eq!(ids(take_keeping(list.clone(), 2, None)), ["1", "2"]);
        assert_eq!(ids(take_keeping(list.clone(), 2, Some("a/4"))), ["1", "4"]);
        assert_eq!(ids(take_keeping(list, 2, Some("a/1"))), ["1", "2"]);
    }
}

#[cfg(test)]
mod ui_tests {
    use crate::store::{ConnState, SessionSummary};
    use crate::ui::QmtApp;
    use crate::ui::{MIN_WINDOW_W, RAIL_W, SIDEBAR_W};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Modifiers, MouseButton, MouseDownEvent, ScrollDelta,
        ScrollEvent, TestAppContext, VisualTestContext, point, px, size,
    };
    use serde_json::{Value, json};

    fn session(id: &str, updated: &str) -> SessionSummary {
        SessionSummary {
            agent_id: "test-agent".into(),
            id: id.into(),
            title: format!("Session {id}"),
            cwd: "/w".into(),
            updated_at: updated.into(),
            root: true,
            open: true,
            lifecycle_known: true,
            ..Default::default()
        }
    }

    /// `n` open sessions, `s1` the most recent; the agent settled.
    fn app(
        n: usize,
        cx: &mut TestAppContext,
    ) -> (
        AnyWindowHandle,
        gpui_kit::Entity<QmtApp>,
        std::rc::Rc<crate::rpc::RpcClient>,
        async_channel::Receiver<String>,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let rt = store.runtime_mut_for_test("test-agent");
        rt.catalog.sessions_loaded = true;
        rt.catalog.can_delete_sessions = true;
        rt.connection.capabilities = Some(json!({
            "methods": ["querymt/session/setPinned", "querymt/session/setLifecycle"],
            "features": { "session_lifecycle": true }
        }));
        rt.catalog.sessions = (1..=n)
            .map(|i| {
                session(
                    &format!("s{i}"),
                    &format!("2026-01-01T00:{:02}:00Z", 60 - i),
                )
            })
            .collect();
        let store = cx.update(|cx| cx.new(|_| store));
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store, window, cx))
        });
        render(handle, cx);
        (handle, app, rpc, requests)
    }

    fn render(handle: AnyWindowHandle, cx: &mut TestAppContext) {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }

    /// A session on another machine names it next to the workspace; however
    /// long the name, it takes no room from the time. One here has no label.
    #[gpui_kit::test]
    fn a_row_names_the_other_machine(cx: &mut TestAppContext) {
        let (handle, app, _rpc, _requests) = app(1, cx);
        let names = ["", "build-laptop", &"build-laptop-".repeat(12)];
        for size in [None, Some(28.)] {
            let mut time = None;
            for name in names {
                cx.update_window(handle, |_, window, cx| {
                    app.update(cx, |app, cx| {
                        app.store.update(cx, |store, _| {
                            store.prefs_mut().ui_font_size = size;
                            store.prefs_mut().show_remote_sessions = true;
                            store.prefs_mut().remote_session_peers = vec!["peer".into()];
                            let rt = store.runtime_mut_for_test("test-agent");
                            rt.catalog.sessions[0].remote =
                                (!name.is_empty()).then(|| crate::store::RemoteOwner {
                                    node_id: "peer".into(),
                                    label: Some(name.into()),
                                    connected: true,
                                });
                        });
                        app.apply_theme(window, cx);
                        cx.notify();
                    });
                    window.render_frame(cx);
                })
                .unwrap();
                let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
                let machine = vcx.debug_bounds("session-machine");
                let at = vcx.debug_bounds("session-time").expect("the time");
                assert_eq!(*time.get_or_insert(at), at, "{size:?} {name}");
                assert_eq!(machine.is_some(), !name.is_empty());
                if let Some(machine) = machine {
                    assert!(machine.size.width > px(20.), "{size:?} {name}: {machine:?}");
                    assert!(machine.right() <= at.left(), "{size:?} {name}: {machine:?}");
                }
            }
        }
    }

    /// Forks and worktree sessions have rows like any other session, with a
    /// mark that makes no row higher; delegates have none.
    #[gpui_kit::test]
    fn forks_have_marked_rows(cx: &mut TestAppContext) {
        let (handle, app, _rpc, requests) = app(2, cx);
        // Room for the sidebar at the larger size.
        gpui_kit::VisualTestContext::from_window(handle, cx)
            .simulate_resize(gpui_kit::size(px(1900.), px(1600.)));
        let store = app.read_with(cx, |app, _| app.store.clone());
        let child = |id: &str, origin: &str| SessionSummary {
            root: false,
            parent: Some("s1".into()),
            fork_origin: Some(origin.into()),
            ..session(id, "2026-01-01T00:00:00Z")
        };
        store.update(cx, |s, cx| {
            s.prefs_mut().show_pinned_sidebar = true;
            let sessions = &mut s.runtime_mut_for_test("test-agent").catalog.sessions;
            sessions[1].pinned = true;
            sessions.extend([
                child("fork", "user"),
                child("wt", "worktree"),
                child("delegate", "delegation"),
                SessionSummary {
                    pinned: true,
                    ..child("pin", "user")
                },
            ]);
            // A question of a fork marks the fork, not the session it is from.
            s.request_for_test(
                "test-agent",
                9,
                "session/request_permission",
                json!({ "sessionId": "fork",
                    "toolCall": { "toolCallId": "t1", "title": "Run ls", "kind": "execute" },
                    "options": [{ "optionId": "o", "name": "Allow", "kind": "allow_once" }] }),
                cx,
            );
        });
        for size in [16., 28.] {
            cx.update_window(handle, |_, window, cx| {
                app.update(cx, |app, cx| {
                    app.store
                        .update(cx, |s, _| s.prefs_mut().ui_font_size = Some(size));
                    app.apply_theme(window, cx);
                    cx.notify();
                });
                window.render_frame(cx);
            })
            .unwrap();
            let mut vcx = VisualTestContext::from_window(handle, cx);
            let mut row = |id: &'static str| vcx.debug_bounds(id).map(|b| b.size.height);
            let (open, pinned) = (row("tab-test-agent/s1"), row("tab-test-agent/s2"));
            assert!(open.is_some() && pinned.is_some());
            assert_eq!(row("tab-test-agent/fork"), open, "{size}");
            assert_eq!(row("tab-test-agent/wt"), open, "{size}");
            assert_eq!(row("tab-test-agent/pin"), pinned, "{size}");
            assert!(row("tab-test-agent/delegate").is_none());
            for id in ["child-mark-fork", "child-mark-wt", "child-mark-pin"] {
                assert!(row(id).is_some(), "{id}");
            }
            assert!(row("child-mark-s1").is_none());
            assert!(row("wait-fork").is_some() && row("wait-s1").is_none());
        }

        // Unpin and close work as for any other session.
        menu_on(handle, "pin", cx);
        click(handle, "side-pin", cx);
        let request = take_title_request(&requests, "_querymt/session/setPinned");
        assert_eq!(request["params"]["pinned"], false);
        assert!(shown_ids(&app, cx).contains(&"pin".into()), "open now");
        menu_on(handle, "fork", cx);
        click(handle, "side-resolve", cx);
        assert!(!shown_ids(&app, cx).contains(&"fork".into()));
    }

    fn shown_ids(app: &gpui_kit::Entity<QmtApp>, cx: &mut TestAppContext) -> Vec<String> {
        app.read_with(cx, |app, cx| {
            app.sidebar_shown(cx)
                .open
                .into_iter()
                .map(|s| s.id)
                .collect()
        })
    }

    /// "Show more pinned" adds a page; "Show less" goes back to the first.
    #[gpui_kit::test]
    fn pinned_list_shows_more_and_less(cx: &mut TestAppContext) {
        let (handle, app, _rpc, _requests) = app(12, cx);
        app.update(cx, |app, cx| {
            app.store.update(cx, |s, _| {
                s.prefs_mut().show_pinned_sidebar = true;
                for s in &mut s.runtime_mut_for_test("test-agent").catalog.sessions {
                    s.pinned = true;
                }
            })
        });
        render(handle, cx);
        let pinned = |cx: &mut TestAppContext| {
            app.read_with(cx, |app, cx| app.sidebar_shown(cx).pinned.len())
        };
        let click = |id: &'static str, cx: &mut TestAppContext| {
            let mut vcx = VisualTestContext::from_window(handle, cx);
            let at = vcx.debug_bounds(id).unwrap_or_else(|| panic!("{id}"));
            vcx.simulate_click(at.center(), Modifiers::none());
            render(handle, cx);
        };
        let has = |id: &'static str, cx: &mut TestAppContext| {
            VisualTestContext::from_window(handle, cx)
                .debug_bounds(id)
                .is_some()
        };
        assert_eq!(pinned(cx), super::PINNED_PAGE);
        assert!(!has("sidebar-less-pinned", cx));
        click("sidebar-more-pinned", cx);
        assert_eq!(pinned(cx), 2 * super::PINNED_PAGE);
        click("sidebar-more-pinned", cx);
        assert_eq!(pinned(cx), 12);
        // All shown: only "Show less" is left.
        assert!(!has("sidebar-more-pinned", cx));
        click("sidebar-less-pinned", cx);
        assert_eq!(pinned(cx), super::PINNED_PAGE);
        assert!(!has("sidebar-less-pinned", cx));
    }

    fn sent(requests: &async_channel::Receiver<String>) -> Vec<Value> {
        std::iter::from_fn(|| requests.try_recv().ok())
            .map(|r| serde_json::from_str(&r).unwrap())
            .collect()
    }

    #[gpui_kit::test]
    fn right_click_offers_the_session_actions(cx: &mut TestAppContext) {
        let (handle, app, _rpc, requests) = app(3, cx);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let row = vcx.debug_bounds("tab-test-agent/s2").expect("row");
        vcx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
        vcx.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::none());
        render(handle, cx);
        app.read_with(cx, |app, _| {
            assert_eq!(app.side.menu.as_ref().unwrap().session.id, "s2");
        });

        // Pin asks the agent; the menu closes.
        let mut vcx = VisualTestContext::from_window(handle, cx);
        for id in [
            "side-resolve",
            "side-archive",
            "side-copy-path",
            "side-copy-id",
        ] {
            assert!(vcx.debug_bounds(id).is_some(), "{id}");
        }
        let pin = vcx.debug_bounds("side-pin").expect("Pin");
        vcx.simulate_click(pin.center(), Modifiers::none());
        assert!(
            sent(&requests)
                .iter()
                .any(|r| r["method"] == "_querymt/session/setPinned"
                    && r["params"]["pinned"] == true),
        );
        app.read_with(cx, |app, _| assert!(app.side.menu.is_none()));

        // Delete asks first.
        render(handle, cx);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let row = vcx.debug_bounds("tab-test-agent/s3").expect("row");
        vcx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
        render(handle, cx);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let delete = vcx.debug_bounds("side-delete").expect("Delete");
        vcx.simulate_click(delete.center(), Modifiers::none());
        app.read_with(cx, |app, _| {
            assert_eq!(app.sessions.confirm_delete.as_ref().unwrap().id, "s3");
        });
    }

    #[gpui_kit::test]
    fn rows_keep_their_place_and_move_by_dragging(cx: &mut TestAppContext) {
        let (handle, app, _rpc, _requests) = app(4, cx);
        assert_eq!(shown_ids(&app, cx), ["s1", "s2", "s3", "s4"]);

        // Activity does not reorder; a new session goes on top.
        let store = app.read_with(cx, |app, _| app.store.clone());
        cx.update(|cx| {
            store.update(cx, |s, _| {
                let rt = s.runtime_mut_for_test("test-agent");
                rt.catalog.sessions[3].updated_at = "2026-02-01T00:00:00Z".into();
                rt.catalog
                    .sessions
                    .push(session("s5", "2026-01-01T00:00:00Z"));
            })
        });
        render(handle, cx);
        assert_eq!(shown_ids(&app, cx), ["s5", "s1", "s2", "s3", "s4"]);

        // Drag s5 (top) down.
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let from = vcx.debug_bounds("tab-test-agent/s5").unwrap().center();
        let s1 = vcx.debug_bounds("tab-test-agent/s1").unwrap();
        let s3 = vcx.debug_bounds("tab-test-agent/s3").unwrap();
        vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(
            point(from.x, from.y + px(10.)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        // Just above s1 is where s5 already is: no line.
        let above_s1 = point(s1.center().x, s1.center().y - px(4.));
        vcx.simulate_mouse_move(above_s1, Some(MouseButton::Left), Modifiers::none());
        app.read_with(cx, |app, _| assert!(app.side.drop_target.is_none()));
        // The lower half of s3: after it.
        let to = point(s3.center().x, s3.center().y + px(4.));
        vcx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
        app.read_with(cx, |app, _| {
            let t = app.side.drop_target.as_ref().expect("drop line");
            assert!(t.key.ends_with("/s3") && t.after);
        });
        // The dragged picture is the row, at its size.
        render(handle, cx);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let preview = vcx.debug_bounds("tab-drag-preview").expect("drag picture");
        assert!((preview.size.width - s3.size.width).abs() < px(2.));
        vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        render(handle, cx);
        assert_eq!(shown_ids(&app, cx), ["s1", "s2", "s3", "s5", "s4"]);
        store.read_with(cx, |s, _| {
            assert_eq!(
                s.prefs().sidebar_open_order[..2],
                ["test-agent/s1", "test-agent/s2"]
            );
        });
        app.read_with(cx, |app, _| assert!(app.side.drop_target.is_none()));
    }

    fn shown_width(app: &gpui_kit::Entity<QmtApp>, cx: &mut TestAppContext) -> f32 {
        app.read_with(cx, |app, cx| f32::from(app.sidebar_width(cx)) - 1.)
    }

    fn saved_width(app: &gpui_kit::Entity<QmtApp>, cx: &mut TestAppContext) -> Option<f32> {
        app.read_with(cx, |app, cx| {
            app.store.read(cx).prefs().widths.sidebar_width
        })
    }

    /// The separator drags the sidebar between its default width and the room
    /// the page needs; the width is remembered, and a double click resets it.
    #[gpui_kit::test]
    fn the_separator_resizes_the_sidebar(cx: &mut TestAppContext) {
        let (handle, app, _rpc, _requests) = app(2, cx);
        let window_w = cx
            .update_window(handle, |_, window, _| {
                f32::from(window.viewport_size().width)
            })
            .unwrap();
        let widest = window_w - (MIN_WINDOW_W - SIDEBAR_W);
        assert!(widest > SIDEBAR_W + 100.);
        let drag = |by: f32, cx: &mut TestAppContext| {
            let mut vcx = VisualTestContext::from_window(handle, cx);
            let line = vcx
                .debug_bounds("sidebar-separator")
                .expect("the separator");
            // Its outer edge, over the page.
            let from = point(line.right() - px(1.), line.center().y);
            let to = |x: f32| point(from.x + px(x), from.y);
            vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            for part in [0.3, 0.6, 1.] {
                let at = to(by * part);
                vcx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
            }
            vcx.simulate_mouse_up(to(by), MouseButton::Left, Modifiers::none());
            render(handle, cx);
        };
        let row = |cx: &mut TestAppContext| {
            let mut vcx = VisualTestContext::from_window(handle, cx);
            vcx.debug_bounds("tab-test-agent/s1").unwrap().size.width
        };
        let narrow = row(cx);

        drag(100., cx);
        assert_eq!(saved_width(&app, cx), Some(SIDEBAR_W + 100.));
        assert_eq!(shown_width(&app, cx), SIDEBAR_W + 100.);
        assert_eq!(row(cx), narrow + px(100.));
        drag(5_000., cx);
        assert_eq!(shown_width(&app, cx), widest);
        drag(-5_000., cx);
        assert_eq!(shown_width(&app, cx), SIDEBAR_W);

        drag(100., cx);
        // The rail keeps its width, and the sidebar comes back as it was.
        for (collapsed, width) in [(true, RAIL_W - 1.), (false, SIDEBAR_W + 100.)] {
            cx.update_window(handle, |_, _, cx| {
                app.update(cx, |app, cx| app.toggle_sidebar(cx))
            })
            .unwrap();
            render(handle, cx);
            assert_eq!(shown_width(&app, cx), width, "collapsed: {collapsed}");
        }

        let mut vcx = VisualTestContext::from_window(handle, cx);
        let at = vcx.debug_bounds("sidebar-separator").unwrap().center();
        for click_count in [1, 2] {
            vcx.simulate_event(MouseDownEvent {
                position: at,
                button: MouseButton::Left,
                click_count,
                ..Default::default()
            });
            vcx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        }
        render(handle, cx);
        assert_eq!(saved_width(&app, cx), None);
        assert_eq!(shown_width(&app, cx), SIDEBAR_W);
    }

    /// The shortcut widens in steps that fit and then goes back to the
    /// default. A window too small for the width does not forget it.
    #[gpui_kit::test]
    fn the_shortcut_cycles_the_sidebar_width(cx: &mut TestAppContext) {
        let (handle, app, _rpc, _requests) = app(1, cx);
        cx.update(crate::ui::bind_keys);
        let mut widths = Vec::new();
        let vcx = &mut VisualTestContext::from_window(handle, cx);
        vcx.simulate_resize(size(px(1320.), px(860.)));
        for _ in 0..5 {
            vcx.simulate_keystrokes("ctrl-shift-b");
            render(handle, vcx);
            widths.push(shown_width(&app, vcx));
        }
        assert_eq!(widths, [352., 452., 552., 652., SIDEBAR_W]);

        vcx.simulate_keystrokes("ctrl-shift-b");
        vcx.simulate_resize(size(px(900.), px(560.)));
        render(handle, vcx);
        assert_eq!(shown_width(&app, vcx), SIDEBAR_W);
        vcx.simulate_keystrokes("ctrl-shift-b");
        vcx.simulate_resize(size(px(1320.), px(860.)));
        render(handle, vcx);
        assert_eq!(shown_width(&app, vcx), 352.);
    }

    /// Right-click the row of session `id`.
    fn menu_on(handle: AnyWindowHandle, id: &str, cx: &mut TestAppContext) {
        let selector: &'static str = Box::leak(format!("tab-test-agent/{id}").into_boxed_str());
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let row = vcx.debug_bounds(selector).expect("row");
        vcx.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
        vcx.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::none());
        render(handle, cx);
    }

    fn click(handle: AnyWindowHandle, id: &'static str, cx: &mut TestAppContext) {
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let at = vcx.debug_bounds(id).expect(id).center();
        vcx.simulate_click(at, Modifiers::none());
        render(handle, cx);
    }

    fn has(handle: AnyWindowHandle, id: &'static str, cx: &mut TestAppContext) -> bool {
        VisualTestContext::from_window(handle, cx)
            .debug_bounds(id)
            .is_some()
    }

    fn title_support(app: &gpui_kit::Entity<QmtApp>, cx: &mut TestAppContext) {
        app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                let rt = s.runtime_mut_for_test("test-agent");
                rt.connection.capabilities = Some(json!({"methods": ["querymt/session/setTitle"]}));
                rt.catalog.sessions[0].pinned = true;
                s.prefs_mut().show_pinned_sidebar = true;
                cx.notify();
            })
        });
    }

    fn take_title_request(requests: &async_channel::Receiver<String>, method: &str) -> Value {
        sent(requests)
            .into_iter()
            .find(|r| r["method"] == method)
            .unwrap_or_else(|| panic!("expected {method}"))
    }

    fn press_title_editor(handle: AnyWindowHandle, keys: &str, cx: &mut TestAppContext) {
        VisualTestContext::from_window(handle, cx).simulate_keystrokes(keys);
        cx.run_until_parked();
        render(handle, cx);
    }

    fn open_title_test_session(
        handle: AnyWindowHandle,
        app: &gpui_kit::Entity<QmtApp>,
        cx: &mut TestAppContext,
    ) {
        app.update(cx, |app, cx| {
            let row = app
                .store
                .read(cx)
                .session_summary("test-agent", "s1")
                .unwrap()
                .clone();
            app.open_summary(&row, cx);
        });
        cx.run_until_parked();
        render(handle, cx);
    }

    #[gpui_kit::test]
    fn all_three_menus_use_the_same_editor_and_target(cx: &mut TestAppContext) {
        let (handle, app, rpc, requests) = app(2, cx);
        title_support(&app, cx);
        // Sample actual layout with animations enabled, both immediately and after an entrance would settle.
        cx.update(|cx| cx.set_reduce_motion(false));
        let select = if cx.update(|cx| cx.platform_info().is_mac()) {
            "cmd-a"
        } else {
            "ctrl-a"
        };
        let save = |title: &str, cx: &mut TestAppContext| {
            click(handle, "edit-title", cx);
            render(handle, cx);
            let submit_position = |cx: &mut TestAppContext| {
                VisualTestContext::from_window(handle, cx)
                    .debug_bounds("title-submit")
                    .expect("the editor is displayed immediately")
                    .center()
            };
            let initial = submit_position(cx);
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(300));
            cx.run_until_parked();
            render(handle, cx);
            assert_eq!(submit_position(cx), initial, "the editor must not slide");
            press_title_editor(handle, select, cx);
            VisualTestContext::from_window(handle, cx).simulate_input(title);
            press_title_editor(handle, "enter", cx);
            let req = take_title_request(&requests, "_querymt/session/setTitle");
            assert_eq!(req["params"], json!({"sessionId":"s1", "title":title}));
            rpc.handle(&json!({"id":req["id"],"result":{"title":title,"updatedAt":"2026-03-01T10:00:00Z"}}).to_string());
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(32));
            cx.run_until_parked();
            render(handle, cx);
            assert!(!has(handle, "title-submit", cx));
        };
        menu_on(handle, "s1", cx);
        save("Sidebar rename", cx);
        app.read_with(cx, |app, cx| {
            assert_eq!(app.sidebar_shown(cx).pinned[0].title, "Sidebar rename")
        });
        app.update(cx, |app, cx| app.go(crate::ui::Page::Sessions, cx));
        render(handle, cx);
        click(handle, "catalog-session-menu-s1", cx);
        save("Catalog rename", cx);
        open_title_test_session(handle, &app, cx);
        let load = take_title_request(&requests, "session/load");
        rpc.handle(
            &json!({"id":load["id"], "result":{"_meta":{"title":"Catalog rename"}}}).to_string(),
        );
        cx.run_until_parked();
        render(handle, cx);
        click(handle, "header-session-menu", cx);
        save("Header rename", cx);
        click(handle, "header-session-menu", cx);
        click(handle, "edit-title", cx);
        click(handle, "title-reset", cx);
        let req = take_title_request(&requests, "_querymt/session/setTitle");
        assert_eq!(req["params"], json!({"sessionId":"s1", "title":null}));
    }

    fn regeneration_support(app: &gpui_kit::Entity<QmtApp>, cx: &mut TestAppContext) {
        title_support(app, cx);
        app.update(cx, |app, cx| {
            app.store.update(cx, |store, cx| {
                let rt = store.runtime_mut_for_test("test-agent");
                rt.connection.regenerates_titles = true;
                cx.notify();
            })
        });
    }

    /// Answer the regeneration request for `s1` with `output` or an error.
    fn answer_regeneration(
        rpc: &crate::rpc::RpcClient,
        requests: &async_channel::Receiver<String>,
        answer: Value,
        handle: AnyWindowHandle,
        cx: &mut TestAppContext,
    ) {
        let mut answer = answer;
        let req = take_title_request(requests, "_querymt/services/call");
        assert_eq!(
            req["params"],
            json!({"service": "session_title", "operation": "regenerate", "input": {"sessionId": "s1"}})
        );
        answer["id"] = req["id"].clone();
        rpc.handle(&answer.to_string());
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(32));
        cx.run_until_parked();
        render(handle, cx);
    }

    fn regenerated(title: &str) -> Value {
        json!({"result": {"output": {"title": title, "updatedAt": "2026-03-01T10:00:00Z",
            "generatedTitle": title, "manualTitleKept": false}}})
    }

    #[gpui_kit::test]
    fn regenerating_acts_at_once_from_all_three_menus(cx: &mut TestAppContext) {
        let (handle, app, rpc, requests) = app(2, cx);
        regeneration_support(&app, cx);
        let shown = |cx: &mut TestAppContext| {
            app.read_with(cx, |app, cx| app.sidebar_shown(cx).pinned[0].title.clone())
        };
        let regenerate = |mark: &'static str, title: &str, cx: &mut TestAppContext| {
            let before = shown(cx);
            click(handle, "regenerate-title", cx);
            cx.run_until_parked();
            render(handle, cx);
            assert!(!has(handle, "edit-title", cx), "the menu closes");
            assert!(!has(handle, "title-submit", cx), "no editor opens");
            assert!(has(handle, mark, cx));
            assert_eq!(shown(cx), before);
            answer_regeneration(&rpc, &requests, regenerated(title), handle, cx);
            assert!(!has(handle, mark, cx));
            assert_eq!(shown(cx), title);
        };
        menu_on(handle, "s1", cx);
        regenerate("pinned-title-pending", "From the sidebar", cx);
        app.update(cx, |app, cx| app.go(crate::ui::Page::Sessions, cx));
        render(handle, cx);
        click(handle, "catalog-session-menu-s1", cx);
        regenerate("catalog-title-pending", "From the list", cx);
        open_title_test_session(handle, &app, cx);
        let load = take_title_request(&requests, "session/load");
        rpc.handle(
            &json!({"id": load["id"], "result": {"_meta": {"title": "From the list"}}}).to_string(),
        );
        cx.run_until_parked();
        render(handle, cx);
        click(handle, "header-session-menu", cx);
        regenerate("header-title-pending", "From the header", cx);
        app.read_with(cx, |app, cx| {
            assert_eq!(app.main_view(cx).unwrap().title, "From the header")
        });
    }

    #[gpui_kit::test]
    fn a_failed_or_hidden_regeneration_is_reported(cx: &mut TestAppContext) {
        let (handle, app, rpc, requests) = app(2, cx);
        regeneration_support(&app, cx);
        let shown = |cx: &mut TestAppContext| {
            app.read_with(cx, |app, cx| app.sidebar_shown(cx).pinned[0].title.clone())
        };
        menu_on(handle, "s1", cx);
        click(handle, "regenerate-title", cx);
        // The row is inert while the title is pending.
        menu_on(handle, "s1", cx);
        for id in ["regenerate-title", "edit-title"] {
            click(handle, id, cx);
            assert!(!has(handle, "title-submit", cx));
        }
        let error = json!({"error": {"code": -32603, "message": "No title model.", "data": {"reason": "failed"}}});
        answer_regeneration(&rpc, &requests, error, handle, cx);
        assert!(sent(&requests).is_empty());
        assert!(has(handle, "title-notice:No title model.", cx));
        assert!(!has(handle, "pinned-title-pending", cx));
        assert_eq!(shown(cx), "Session s1");

        click(handle, "regenerate-title", cx);
        let hidden = json!({"result": {"output": {"title": "Session s1",
            "updatedAt": "2026-03-01T10:00:00Z", "generatedTitle": "New", "manualTitleKept": true}}});
        answer_regeneration(&rpc, &requests, hidden, handle, cx);
        assert!(has(
            handle,
            "title-notice:Reset it in Edit title to show the new one: New",
            cx
        ));
        assert_eq!(shown(cx), "Session s1");
    }

    #[gpui_kit::test]
    fn agents_without_a_title_service_keep_manual_editing(cx: &mut TestAppContext) {
        let (handle, app, rpc, requests) = app(2, cx);
        title_support(&app, cx);
        menu_on(handle, "s1", cx);
        click(handle, "regenerate-title", cx);
        assert!(!has(handle, "title-submit", cx));
        assert!(sent(&requests).is_empty());
        click(handle, "edit-title", cx);
        assert!(has(handle, "title-submit", cx));

        let service = |name: &str, status: &str, operations: Value| json!({"services": [{"name": name, "status": status, "operations": operations}]});
        let titles = "session_title";
        for (methods, answer, expected) in [
            (json!([]), None, false),
            (json!(["querymt/services/list"]), None, false),
            (
                json!(["querymt/services/list", "querymt/services/call"]),
                Some(json!({"services": []})),
                false,
            ),
            (
                json!(["querymt/services/list", "querymt/services/call"]),
                Some(service(titles, "disabled", json!(["regenerate"]))),
                false,
            ),
            (
                json!(["querymt/services/list", "querymt/services/call"]),
                Some(service(titles, "error", json!(["regenerate"]))),
                false,
            ),
            (
                json!(["querymt/services/list", "querymt/services/call"]),
                Some(service(titles, "ready", json!([]))),
                false,
            ),
            (
                json!(["querymt/services/list", "querymt/services/call"]),
                Some(service("other", "ready", json!(["regenerate"]))),
                false,
            ),
            (
                json!(["querymt/services/list", "querymt/services/call"]),
                Some(service(titles, "ready", json!(["regenerate"]))),
                true,
            ),
        ] {
            let store = app.read_with(cx, |app, _| app.store.clone());
            store.update(cx, |store, _| {
                store
                    .runtime_mut_for_test("test-agent")
                    .connection
                    .capabilities = Some(json!({"methods": methods}));
            });
            let (store, client) = (store.downgrade(), rpc.clone());
            let result = std::rc::Rc::new(std::cell::Cell::new(None));
            let found = result.clone();
            cx.spawn(async move |cx| {
                use crate::store::titles::regenerates_titles;
                found.set(Some(
                    regenerates_titles(&store, "test-agent", &client, &cx).await,
                ));
            })
            .detach();
            cx.run_until_parked();
            if let Some(answer) = answer {
                let req = take_title_request(&requests, "_querymt/services/list");
                rpc.handle(&json!({"id": req["id"], "result": answer}).to_string());
                cx.run_until_parked();
            }
            assert!(sent(&requests).is_empty());
            assert_eq!(result.get(), Some(expected), "{methods}");
        }
    }

    /// A title made of a prompt is shown, and offered for editing, as one line
    /// of text; one that may be typed reaches the editor as it is.
    #[gpui_kit::test]
    fn the_editor_keeps_what_was_typed(cx: &mut TestAppContext) {
        for (title, shown, offered) in [
            (
                "see this\n```\non main",
                "see this on main",
                "see this on main",
            ),
            ("**Plan**  for `x`", "Plan  for x", "**Plan**  for `x`"),
        ] {
            let (handle, app, rpc, requests) = app(2, cx);
            title_support(&app, cx);
            open_title_test_session(handle, &app, cx);
            let load = take_title_request(&requests, "session/load");
            let result = json!({ "_meta": { "title": title } });
            rpc.handle(&json!({ "id": load["id"], "result": result }).to_string());
            cx.run_until_parked();
            render(handle, cx);
            app.read_with(cx, |app, cx| {
                assert_eq!(app.main_view(cx).unwrap().title, shown);
                let row = &app.sidebar_shown(cx).pinned[0];
                assert_eq!(row.display_title(), shown);
            });
            menu_on(handle, "s1", cx);
            click(handle, "edit-title", cx);
            click(handle, "title-submit", cx);
            let req = take_title_request(&requests, "_querymt/session/setTitle");
            assert_eq!(req["params"]["title"], offered);
        }
    }

    #[gpui_kit::test]
    fn cancel_and_failed_saves_preserve_the_displayed_title(cx: &mut TestAppContext) {
        let (handle, app, rpc, requests) = app(2, cx);
        title_support(&app, cx);
        menu_on(handle, "s1", cx);
        click(handle, "edit-title", cx);
        press_title_editor(handle, "escape", cx);
        assert!(!has(handle, "title-submit", cx));
        assert!(
            sent(&requests)
                .iter()
                .all(|r| r["method"] != "_querymt/session/setTitle")
        );
        menu_on(handle, "s1", cx);
        click(handle, "edit-title", cx);
        click(handle, "title-reset", cx);
        let req = take_title_request(&requests, "_querymt/session/setTitle");
        rpc.handle(
            &json!({"id":req["id"],"error":{"code":-32603,"message":"Storage failed."}})
                .to_string(),
        );
        cx.run_until_parked();
        render(handle, cx);
        assert!(has(handle, "title-error:Storage failed.", cx));
        app.read_with(cx, |app, cx| {
            assert_eq!(app.sidebar_shown(cx).pinned[0].title, "Session s1")
        });
    }

    #[gpui_kit::test]
    fn dismissing_a_pending_rename_keeps_the_request_live(cx: &mut TestAppContext) {
        let (handle, app, rpc, requests) = app(2, cx);
        title_support(&app, cx);
        let key = crate::session::open::SessionKey::new("test-agent", "s1");
        menu_on(handle, "s1", cx);
        click(handle, "edit-title", cx);
        click(handle, "title-submit", cx);
        let req = take_title_request(&requests, "_querymt/session/setTitle");

        click(handle, "title-cancel", cx);
        assert!(!has(handle, "title-submit", cx));
        app.read_with(cx, |app, cx| {
            assert!(app.store.read(cx).title_pending(&key));
        });

        rpc.handle(
            &json!({"id":req["id"],"result":{"title":"Committed title","updatedAt":"2026-03-01T10:00:00Z"}})
                .to_string(),
        );
        cx.run_until_parked();
        render(handle, cx);
        assert!(!has(handle, "title-submit", cx));
        app.read_with(cx, |app, cx| {
            assert!(!app.store.read(cx).title_pending(&key));
            assert_eq!(app.sidebar_shown(cx).pinned[0].title, "Committed title");
        });

        menu_on(handle, "s1", cx);
        click(handle, "edit-title", cx);
        click(handle, "title-reset", cx);
        let req = take_title_request(&requests, "_querymt/session/setTitle");
        press_title_editor(handle, "escape", cx);
        assert!(!has(handle, "title-submit", cx));
        rpc.handle(
            &json!({"id":req["id"],"error":{"code":-32603,"message":"Storage failed."}})
                .to_string(),
        );
        cx.run_until_parked();
        render(handle, cx);
        assert!(!has(handle, "title-submit", cx));
        app.read_with(cx, |app, cx| {
            assert!(!app.store.read(cx).title_pending(&key));
            assert_eq!(app.sidebar_shown(cx).pinned[0].title, "Committed title");
        });
    }

    #[gpui_kit::test]
    fn unsupported_desktop_sessions_have_no_edit_entry(cx: &mut TestAppContext) {
        for remote in [false, true] {
            let (handle, app, rpc, requests) = app(2, cx);
            if remote {
                title_support(&app, cx);
                app.update(cx, |app, cx| {
                    app.store.update(cx, |store, cx| {
                        store.runtime_mut_for_test("test-agent").catalog.sessions[0].remote =
                            Some(crate::store::RemoteOwner {
                                node_id: "peer".into(),
                                label: None,
                                connected: true,
                            });
                        store.prefs_mut().show_remote_sessions = true;
                        store.prefs_mut().remote_session_peers.push("peer".into());
                        cx.notify();
                    })
                });
                render(handle, cx);
            }
            menu_on(handle, "s1", cx);
            assert!(!has(handle, "edit-title", cx));
            open_title_test_session(handle, &app, cx);
            let load = take_title_request(&requests, "session/load");
            rpc.handle(&json!({"id":load["id"],"result":{}}).to_string());
            cx.run_until_parked();
            render(handle, cx);
            click(handle, "header-session-menu", cx);
            assert!(!has(handle, "edit-title", cx));
            app.update(cx, |app, cx| app.go(crate::ui::Page::Sessions, cx));
            render(handle, cx);
            click(handle, "catalog-session-menu-s1", cx);
            assert!(!has(handle, "edit-title", cx));
        }
    }

    fn title_notification(
        app: &gpui_kit::Entity<QmtApp>,
        method: &str,
        params: Value,
        cx: &mut TestAppContext,
    ) {
        app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                s.notify_for_test("test-agent", method, params, cx)
            })
        });
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn committed_results_and_live_patches_refresh_title_surfaces(cx: &mut TestAppContext) {
        let (handle, app, rpc, requests) = app(2, cx);
        title_support(&app, cx);
        let key = crate::session::open::SessionKey::new("test-agent", "s1");
        let task = app.update(cx, |app, cx| {
            app.store.update(cx, |store, cx| {
                store.change_title(key, Some("Draft".into()), cx)
            })
        });
        cx.run_until_parked();
        let req = take_title_request(&requests, "_querymt/session/setTitle");
        rpc.handle(&json!({"id":req["id"],"result":{"title":"Committed title","updatedAt":"2026-03-01T10:00:00Z"}}).to_string());
        cx.run_until_parked();
        assert!(task.is_ready());
        app.read_with(cx, |app, cx| {
            assert_eq!(app.sidebar_shown(cx).pinned[0].title, "Committed title");
            assert!(app.main_view(cx).is_none());
        });
        cx.update(crate::ui::keys::bind_keys);
        let quick_open = if cx.update(|cx| cx.platform_info().is_mac()) {
            "cmd-p"
        } else {
            "ctrl-p"
        };
        press_title_editor(handle, quick_open, cx);
        VisualTestContext::from_window(handle, cx).simulate_input("Committed title");
        cx.run_until_parked();
        render(handle, cx);
        app.read_with(cx, |app, _| {
            assert!(app.palette_ui.rows.iter().flatten().any(|target| matches!(target,
                crate::ui::keys::PaletteTarget::Session(s) if s.id == "s1" && s.title == "Committed title"
            )));
        });
        press_title_editor(handle, "escape", cx);
        open_title_test_session(handle, &app, cx);
        let load = take_title_request(&requests, "session/load");
        rpc.handle(&json!({"id":load["id"],"result":{}}).to_string());
        title_notification(
            &app,
            "session/update",
            json!({"sessionId":"s1","update":{"sessionUpdate":"session_info_update","title":"From another client"}}),
            cx,
        );
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(32));
        cx.run_until_parked();
        app.read_with(cx, |app, cx| {
            assert_eq!(app.main_view(cx).unwrap().title, "From another client");
            assert_eq!(app.sidebar_shown(cx).pinned[0].title, "From another client");
        });
    }

    #[gpui_kit::test]
    fn older_reads_do_not_replace_a_newer_title_patch(cx: &mut TestAppContext) {
        let (handle, app, rpc, requests) = app(2, cx);
        title_support(&app, cx);
        open_title_test_session(handle, &app, cx);
        let load = take_title_request(&requests, "session/load");
        title_notification(
            &app,
            "_querymt/session/runtimeChanged",
            json!({"session_id":"s1"}),
            cx,
        );
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(1201));
        cx.run_until_parked();
        let list = take_title_request(&requests, "session/list");
        let key = crate::session::open::SessionKey::new("test-agent", "s1");
        let _task = app.update(cx, |app, cx| {
            app.store.update(cx, |store, cx| {
                store.change_title(key, Some("Older reply".into()), cx)
            })
        });
        cx.run_until_parked();
        let rename = take_title_request(&requests, "_querymt/session/setTitle");
        title_notification(
            &app,
            "session/update",
            json!({"sessionId":"s1","update":{"sessionUpdate":"session_info_update","title":"Newer patch"}}),
            cx,
        );
        rpc.handle(&json!({"id":load["id"],"result":{"_meta":{"title":"Stale load"}}}).to_string());
        rpc.handle(&json!({"id":rename["id"],"result":{"title":"Older reply","updatedAt":"2026-03-01T10:00:00Z"}}).to_string());
        rpc.handle(&json!({"id":list["id"],"result":{"sessions":[{"sessionId":"s1","title":"Stale list"}]}}).to_string());
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(32));
        cx.run_until_parked();
        take_title_request(&requests, "session/list");
        app.read_with(cx, |app, cx| {
            assert_eq!(app.main_view(cx).unwrap().title, "Newer patch");
            assert_eq!(app.sidebar_shown(cx).pinned[0].title, "Newer patch");
        });
    }

    #[gpui_kit::test]
    fn the_menu_moves_a_row_to_the_top_or_bottom(cx: &mut TestAppContext) {
        let (handle, app, _rpc, _requests) = app(4, cx);
        menu_on(handle, "s3", cx);
        click(handle, "side-move-top", cx);
        assert_eq!(shown_ids(&app, cx), ["s3", "s1", "s2", "s4"]);
        app.read_with(cx, |app, _| assert!(app.side.menu.is_none()));

        menu_on(handle, "s1", cx);
        click(handle, "side-move-bottom", cx);
        assert_eq!(shown_ids(&app, cx), ["s3", "s2", "s4", "s1"]);

        // Each end offers only the way out of it.
        menu_on(handle, "s1", cx);
        assert!(has(handle, "side-move-top", cx) && !has(handle, "side-move-bottom", cx));
        menu_on(handle, "s3", cx);
        assert!(!has(handle, "side-move-top", cx) && has(handle, "side-move-bottom", cx));
    }

    /// The menu with all its actions, in a window too short for it at a large
    /// interface size: it keeps inside the window and scrolls, and the wheel
    /// over it moves no session under it.
    #[gpui_kit::test]
    fn a_menu_taller_than_the_window_scrolls(cx: &mut TestAppContext) {
        use crate::ui::test_window::{fit, scroll};
        let (handle, app, _rpc, requests) = app(3, cx);
        title_support(&app, cx);
        app.update(cx, |app, cx| {
            app.store.update(cx, |s, _| {
                let rt = s.runtime_mut_for_test("test-agent");
                rt.catalog.can_fork_sessions = true;
                rt.catalog.sessions[0].pinned = false;
                rt.connection.capabilities = Some(json!({
                    "methods": ["querymt/session/setPinned", "querymt/session/setLifecycle",
                        "querymt/session/setTitle"],
                    "features": { "session_lifecycle": true }
                }));
            })
        });
        let bounds = |cx: &mut TestAppContext, id: &'static str| {
            VisualTestContext::from_window(handle, cx)
                .debug_bounds(id)
                .expect(id)
        };
        for at in [
            (16., 1300., 860.),
            (16., 900., 560.),
            (28., 900., 560.),
            (32., 900., 560.),
        ] {
            fit(cx, handle, &app, at);
            let (ui, _, height) = at;
            let folded = app.read_with(cx, |app, _| app.side.folded);
            if folded {
                // The rail has no room for a session: scroll to it.
                scroll(cx, handle, point(px(ui), px(height / 2.)), 3000.);
            }
            menu_on(handle, "s1", cx);
            let menu = bounds(cx, "side-menu");
            // It opens at the pointer, which is on the menu, not on the row
            // behind it: another press there does not close it.
            VisualTestContext::from_window(handle, cx).simulate_mouse_down(
                point(menu.left(), menu.center().y),
                MouseButton::Left,
                Modifiers::none(),
            );
            app.read_with(cx, |app, _| assert!(app.side.menu.is_some(), "{at:?}"));
            let margin = px(ui / 2.);
            assert!(menu.top() >= margin - px(1.), "{at:?}: {menu:?}");
            assert!(menu.bottom() <= px(height), "{at:?}: {menu:?}");
            let row = bounds(cx, "tab-test-agent/s1");
            assert!(bounds(cx, "edit-title").top() >= menu.top(), "{at:?}");
            // One size: rows do not shrink to fit.
            for id in ["edit-title", "side-pin", "side-copy-id", "side-delete"] {
                assert_eq!(bounds(cx, id).size.height, px(28. * ui / 16.), "{id}");
            }

            scroll(cx, handle, menu.center(), 3000.);
            assert_eq!(bounds(cx, "side-menu"), menu, "{at:?}: it stays put");
            assert_eq!(bounds(cx, "tab-test-agent/s1"), row, "{at:?}");
            let delete = bounds(cx, "side-delete");
            assert!(
                delete.bottom() <= menu.bottom() && delete.top() >= menu.top(),
                "{at:?}: Delete at {delete:?} in {menu:?}"
            );
            // A scroll chose nothing, and a click on the last action does
            // only what it says: it asks first.
            app.read_with(cx, |app, _| {
                assert!(app.side.menu.is_some() && app.sessions.confirm_delete.is_none())
            });
            sent(&requests);
            click(handle, "side-delete", cx);
            app.update(cx, |app, cx| {
                assert!(app.side.menu.is_none());
                assert_eq!(app.sessions.confirm_delete.take().unwrap().id, "s1");
                cx.notify();
            });
            assert!(sent(&requests).is_empty(), "nothing deleted");
            render(handle, cx);

            // Escape and a press outside close it.
            menu_on(handle, "s1", cx);
            VisualTestContext::from_window(handle, cx).simulate_keystrokes("escape");
            app.read_with(cx, |app, _| assert!(app.side.menu.is_none(), "{at:?}"));
            render(handle, cx);
            menu_on(handle, "s1", cx);
            let outside = point(menu.right() + px(20.), menu.center().y);
            VisualTestContext::from_window(handle, cx).simulate_mouse_down(
                outside,
                MouseButton::Left,
                Modifiers::none(),
            );
            app.read_with(cx, |app, _| assert!(app.side.menu.is_none(), "{at:?}"));
            render(handle, cx);
        }
    }

    /// `app(3)` on an agent that forks, with the menu's Fork clicked on s2.
    fn fork_from_menu(
        cx: &mut TestAppContext,
    ) -> (
        AnyWindowHandle,
        gpui_kit::Entity<QmtApp>,
        std::rc::Rc<crate::rpc::RpcClient>,
        Value,
    ) {
        let (handle, app, rpc, requests) = app(3, cx);
        let store = app.read_with(cx, |app, _| app.store.clone());
        cx.update(|cx| {
            store.update(cx, |s, _| {
                s.runtime_mut_for_test("test-agent")
                    .catalog
                    .can_fork_sessions = true;
            })
        });
        sent(&requests);
        menu_on(handle, "s2", cx);
        click(handle, "side-fork", cx);
        cx.run_until_parked();
        let request = sent(&requests)
            .into_iter()
            .find(|r| r["method"] == "session/fork")
            .expect("session/fork sent");
        // From the last turn: no fork point, the agent takes the last message.
        assert_eq!(request["params"]["sessionId"], "s2");
        assert!(request["params"].get("_meta").is_none());
        // Working: the menu stays open and says so.
        render(handle, cx);
        app.read_with(cx, |app, _| assert!(app.side.menu.is_some()));
        assert!(has(handle, "side-fork-spin", cx));
        (handle, app, rpc, request)
    }

    #[gpui_kit::test]
    fn fork_from_last_turn_opens_the_fork(cx: &mut TestAppContext) {
        let (handle, app, rpc, request) = fork_from_menu(cx);
        rpc.handle(&json!({ "id": request["id"], "result": { "sessionId": "f1" } }).to_string());
        cx.run_until_parked();
        render(handle, cx);
        app.read_with(cx, |app, cx| {
            assert!(app.side.menu.is_none());
            assert_eq!(app.page, crate::ui::Page::Session);
            let store = app.store.read(cx);
            let view = app.main_view(cx).expect("fork open");
            assert_eq!(
                (view.session_id.as_str(), view.title.as_str()),
                ("f1", "Fork of Session s2")
            );
            let fork = store.session_summary("test-agent", "f1").unwrap();
            assert_eq!(fork.parent.as_deref(), Some("s2"));
            assert!(!store.fork_pending_for("test-agent"));
        });
    }

    #[gpui_kit::test]
    fn a_failed_fork_from_the_menu_says_why(cx: &mut TestAppContext) {
        let (handle, app, rpc, request) = fork_from_menu(cx);
        rpc.handle(
            &json!({ "id": request["id"], "error": { "code": -32603, "message": "boom" } })
                .to_string(),
        );
        cx.run_until_parked();
        render(handle, cx);
        app.read_with(cx, |app, cx| {
            let menu = app.side.menu.as_ref().expect("menu stays open");
            assert!(menu.fork_error.as_deref().unwrap().contains("boom"));
            assert!(app.main_view(cx).is_none());
        });
        assert!(has(handle, "side-fork-error", cx));
    }

    /// A press on the bare title bar arms a window drag; a release over a
    /// title chip (which occludes the bar) disarms it, so a later hover with
    /// no button held does not move the window.
    #[gpui_kit::test]
    fn a_release_over_a_title_chip_ends_the_header_drag(cx: &mut TestAppContext) {
        let (handle, app, _rpc, _requests) = app(1, cx);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let header = vcx.debug_bounds("app-header").expect("the title bar");
        let bare = point(header.left() + px(2.), header.center().y);
        let chip = vcx
            .debug_bounds("hdr-theme")
            .expect("a title chip")
            .center();
        vcx.simulate_mouse_down(bare, MouseButton::Left, Modifiers::none());
        assert!(app.read_with(&vcx, |app, _| app.header_drag), "armed");
        vcx.simulate_mouse_up(chip, MouseButton::Left, Modifiers::none());
        assert!(!app.read_with(&vcx, |app, _| app.header_drag), "disarmed");
    }

    #[gpui_kit::test]
    fn the_open_list_grows_as_it_is_scrolled(cx: &mut TestAppContext) {
        let (handle, app, _rpc, _requests) = app(50, cx);
        assert_eq!(shown_ids(&app, cx).len(), super::OPEN_PAGE);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let row = vcx.debug_bounds("tab-test-agent/s1").unwrap().center();
        for _ in 0..3 {
            vcx.simulate_event(ScrollEvent {
                position: row,
                delta: ScrollDelta::Pixels(point(px(0.), px(-5000.))),
                ..Default::default()
            });
            render(handle, cx);
        }
        let shown = shown_ids(&app, cx).len();
        assert!(shown > super::OPEN_PAGE);
        // Virtual: of the rows loaded, only those in view are built. The
        // first ones scrolled away; the last is on screen.
        let mut vcx = VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tab-test-agent/s1").is_none());
        let built = (1..=shown)
            .filter(|i| {
                let id: &'static str = Box::leak(format!("tab-test-agent/s{i}").into_boxed_str());
                vcx.debug_bounds(id).is_some()
            })
            .count();
        assert!(built > 0 && built < shown, "{built} of {shown} rows built");
    }

    #[gpui_kit::test]
    fn the_line_above_the_first_row_is_not_clipped(cx: &mut TestAppContext) {
        let (handle, app, _rpc, _requests) = app(3, cx);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let from = vcx.debug_bounds("tab-test-agent/s3").unwrap().center();
        let s1 = vcx.debug_bounds("tab-test-agent/s1").unwrap();
        let s2 = vcx.debug_bounds("tab-test-agent/s2").unwrap();
        vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(
            point(from.x, from.y - px(10.)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        let to = point(s1.center().x, s1.center().y - px(4.));
        vcx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
        app.read_with(cx, |app, _| {
            let t = app.side.drop_target.as_ref().expect("drop line");
            assert!(t.key.ends_with("/s1") && !t.after);
        });
        // The list scrolls from s1's top: the line stays inside the row.
        render(handle, cx);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let line = vcx.debug_bounds("tab-drop-line").expect("line shown");
        assert!(line.top() >= s1.top() && line.bottom() <= s1.bottom());

        // Between rows it sits in the gap, as before.
        let to = point(s2.center().x, s2.center().y - px(4.));
        vcx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
        render(handle, cx);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let line = vcx.debug_bounds("tab-drop-line").expect("line shown");
        assert!(line.top() < s2.top() && line.bottom() > s1.bottom());
        vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    }

    #[gpui_kit::test]
    fn the_collapsed_rail_lists_and_grows_like_the_sidebar(cx: &mut TestAppContext) {
        let (handle, app, _rpc, _requests) = app(50, cx);
        let store = app.read_with(cx, |app, _| app.store.clone());
        cx.update(|cx| store.update(cx, |s, _| s.prefs_mut().sidebar_collapsed = true));
        render(handle, cx);
        assert_eq!(shown_ids(&app, cx).len(), super::OPEN_PAGE);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        // The whole page is listed (not the old ten), but only the tiles in
        // view are built: the page's last one (`OPEN_PAGE` is 20) is below.
        assert!(vcx.debug_bounds("tab-test-agent/s1").is_some());
        assert!(vcx.debug_bounds("tab-test-agent/s20").is_none());
        let tile = vcx.debug_bounds("tab-test-agent/s1").unwrap().center();
        for _ in 0..3 {
            vcx.simulate_event(ScrollEvent {
                position: tile,
                delta: ScrollDelta::Pixels(point(px(0.), px(-5000.))),
                ..Default::default()
            });
            render(handle, cx);
        }
        assert!(shown_ids(&app, cx).len() > super::OPEN_PAGE);
    }

    /// Frame cost with a large catalog, the sidebar in each state.
    /// `cargo test --release -- --ignored sidebar_frame_cost --nocapture`.
    #[gpui_kit::test]
    #[ignore]
    fn sidebar_frame_cost(cx: &mut TestAppContext) {
        let (handle, app, _rpc, _requests) = app(1500, cx);
        let time = |label: &str, cx: &mut TestAppContext| {
            render(handle, cx);
            let t = std::time::Instant::now();
            for _ in 0..20 {
                cx.update_window(handle, |_, window, cx| {
                    window.refresh();
                    window.render_frame(cx);
                })
                .unwrap();
            }
            let ms = t.elapsed().as_secs_f64() * 1000. / 20.;
            eprintln!("{label}: {ms:.2} ms/frame");
        };
        time("expanded, first page", cx);
        app.update(cx, |app, _| app.side.open_limit = 1500);
        time("expanded, scrolled to the end", cx);
        let store = app.read_with(cx, |app, _| app.store.clone());
        cx.update(|cx| store.update(cx, |s, _| s.prefs_mut().sidebar_collapsed = true));
        time("rail, scrolled to the end", cx);
        app.update(cx, |app, _| app.side.open_limit = super::OPEN_PAGE);
        time("rail, first page", cx);
    }

    #[gpui_kit::test]
    fn waiting_sessions_and_troubled_agents_are_marked(cx: &mut TestAppContext) {
        let (handle, app, _rpc, _requests) = app(3, cx);
        let store = app.read_with(cx, |app, _| app.store.clone());
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.request_for_test(
                    "test-agent",
                    9,
                    "session/request_permission",
                    json!({ "sessionId": "s2",
                        "toolCall": { "toolCallId": "t1", "title": "Run ls", "kind": "execute" },
                        "options": [{ "optionId": "o", "name": "Allow", "kind": "allow_once" }] }),
                    cx,
                )
            })
        });
        render(handle, cx);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("wait-s2").is_some());
        assert!(vcx.debug_bounds("wait-s1").is_none());
        assert!(vcx.debug_bounds("agents-attention").is_none());

        cx.update(|cx| {
            store.update(cx, |s, _| {
                s.runtime_mut_for_test("other").connection.state =
                    ConnState::Failed("spawn failed".into());
                let template = s.configs()[0].clone();
                s.configs_mut().push(crate::store::AgentConfig {
                    id: "other".into(),
                    name: "Other".into(),
                    ..template
                });
            })
        });
        render(handle, cx);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("agents-attention").is_some());
        store.read_with(cx, |s, _| {
            assert_eq!(
                s.agents_needing_attention(),
                [("Other".to_string(), "failed: spawn failed".to_string())]
            );
        });
    }
}
