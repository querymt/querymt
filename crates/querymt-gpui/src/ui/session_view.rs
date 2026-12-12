//! Session page, modelled on the desktop app's chat view: header with status
//! and context ring, a virtualized transcript (user bubbles, markdown replies,
//! collapsible work groups of reasoning + tool calls with diffs / terminal
//! output), an activity bar, a scroll-to-latest pill, pending requests, the
//! plan, and a composer that mirrors the desktop one (+ / model / options,
//! stop, steer / queue, attachments).

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use super::{find, md};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::input::{Enter, IndentInline, OutdentInline, Textarea};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarAxis, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

mod tool_cards;

use super::connectors::oauth_flow_box;
use super::kit;
use super::kit::ButtonExt as _;
use super::kit::badged_tone;
use super::kit::{accent_btn, flat_btn};
use super::session_pane::{Blocked, SessionPane, SessionPaneEvent};
use super::start::{mode_tone, toolbar_button};
use crate::session::accept::{self, AcceptArgs, DelegationRef};
use crate::session::commands::{CommandTraits, recognise};
use crate::session::open::{Delivery, ReconnectOrigin, SessionKey};
use crate::session::question::{self, AnswersView};
use crate::session::result_view::ResultView;
use crate::session::worktree_reply::WorktreeReply;
use crate::session::{
    COMPACTING_LABEL, CommandState, Compaction, CompactionStatus, Item, ItemKind, SelectOption,
    SessionView, Thought, ToolCall, UserAttachment, WorkEntry,
};
use crate::store::worktree::WorktreeAction;
use crate::theme::Palette;
use crate::usage::{self, TokenKey};
use crate::util::{human_size, workspace_name};
use querymt_agent_session_core::view::SlashCommandView;

const OUTPUT_LINES: usize = 80;
/// Floating composer: height of the fade above it, and its background-colored halo.
const COMPOSER_FADE_H: f32 = 28.;
/// Height of the slot the activity bar, waiting bubble and scroll pill float
/// in above the composer (their pill height). Like [`TOOL_LINE_H`] and the
/// block heights below, it is in design pixels at the default 16 px rem and
/// laid out with [`kit::rpx`], so it follows the window's rem size with the
/// text inside it.
const DOCK_ROW_H: f32 = 32.;
/// Share of the window height the pending request cards above the composer
/// may take before they scroll.
const REQUEST_CARDS_MAX_FRACTION: f32 = 0.5;
const COMPOSER_HALO_BLUR: f32 = 10.;
const COMPOSER_HALO_SPREAD: f32 = 2.;
/// Stacked copies of the halo: more layers = denser edge.
const COMPOSER_HALO_LAYERS: usize = 5;
/// How much the page background veils text that scrolled under the floating
/// area (beside and below the composer): 1.0 hides it, 0.0 shows it fully.
const COMPOSER_VEIL: f32 = 0.72;
/// Fade along the transcript's top edge, under the title bar: as tall as the
/// composer halo reaches (spread + blur) and stacked the same number of times,
/// so both edges dissolve text with the same size and density.
const TRANSCRIPT_TOP_FADE_H: f32 = COMPOSER_HALO_SPREAD + COMPOSER_HALO_BLUR;
/// Attached tool cards scroll inside fixed-height blocks, like the desktop:
/// read and terminal output `max-height: 18rem`, diffs 40 lines tall.
pub(super) const TOOL_LINE_H: f32 = 18.;
/// Code size of every tool card (shell, read, search, edit header, ...), in
/// design px at the default Code size: the theme's own 13 px, which is also
/// what the edit card's diff lines use. Pass it to `mono_px`/`mono_px_at` so
/// the Code size setting still scales it.
pub(super) const CODE_PX: f32 = 13.;
const READ_BLOCK_MAX_H: f32 = 288.;
const TERMINAL_BLOCK_MAX_H: f32 = 288.;
const DIFF_BLOCK_MAX_H: f32 = TOOL_LINE_H * 40.;
/// Code lines shown for a read result before "N more lines".
const READ_LINES: usize = 200;
/// `QmtApp::copied` keys of the title bar / session menu copy targets.
const COPIED_TITLE_PATH: &str = "@title-path";
const COPIED_TITLE_ID: &str = "@title-id";
const COPIED_MENU_PATH: &str = "@menu-path";
const COPIED_MENU_ID: &str = "@menu-id";
const COPIED_MENU_CHECKOUT: &str = "@menu-checkout";
const COPIED_DETAILS_CHECKOUT: &str = "@details-checkout";
/// Copied flash key and expanded-state key of the load-error report.
const COPIED_ERROR_DETAILS: &str = "@load-error-details";
const ERROR_DETAILS_KEY: &str = "@load-error-details-open";

/// Desktop `.copy-chip-copied`: an accent check + "copied" laid over the chip,
/// at least as wide as it (so it hides the label), growing if the label is shorter.
fn copied_badge(p: &Palette) -> Div {
    h_flex()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .min_w_full()
        .px_1()
        .gap_1()
        .justify_center()
        .rounded(px(4.))
        .bg(p.card)
        .text_color(p.text)
        .whitespace_nowrap()
        .child(kit::icon(IconName::Check, 11., p.accent))
        .child("copied")
}

/// Tooltip of a click-to-copy target: the value muted (monospace for IDs)
/// above the hint; just "Copied" while the copy feedback shows (`value: None`).
fn copy_tooltip(
    value: Option<String>,
    hint: &'static str,
    dim: Hsla,
    mono: Option<SharedString>,
) -> Tooltip {
    Tooltip::element(move |_, _| match &value {
        Some(v) => v_flex()
            .max_w(px(kit::TOOLTIP_MAX_W))
            .gap_0p5()
            .child(
                div()
                    .text_color(dim)
                    .when_some(mono.clone(), |el, family| el.font_family(family).text_xs())
                    .child(v.clone()),
            )
            .child(div().child(hint))
            .into_any_element(),
        None => div().child("Copied").into_any_element(),
    })
}

/// Desktop `--session-chat-max` (52rem).
pub(super) const CHAT_MAX: f32 = 832.;
/// Transcript column of a compact pane (the quick panel is 680 px wide).
const COMPACT_CHAT_MAX: f32 = 640.;
/// Size of the conversation's text in the HUD. Deliberately a fixed physical
/// size, not rem-scaled: the HUD is a system-font overlay whose size is not
/// part of the app's font-size appearance (undecided; see `Density::Compact`).
const COMPACT_PROSE_PX: f32 = 14.5;

/// How much a session pane shows. The row renderers are the same in both;
/// compact changes defaults and limits only (design D6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Density {
    /// The main window.
    #[default]
    Comfortable,
    /// The quick panel: collapsed rows, small caps, hover actions, a one-line
    /// composer, no usage ring, details or options panel.
    // Built by the quick panel (tasks 6.x) and by tests until then.
    #[cfg_attr(not(test), allow(dead_code))]
    Compact,
}

impl Density {
    pub(crate) fn is_compact(self) -> bool {
        self == Self::Compact
    }

    /// Lines of tool output and parameters shown before "N more lines".
    fn output_lines(self) -> usize {
        match self {
            Self::Comfortable => OUTPUT_LINES,
            Self::Compact => 20,
        }
    }

    /// Lines of a generic card's arguments shown before "N more lines".
    fn args_lines(self) -> usize {
        match self {
            Self::Comfortable => 12,
            Self::Compact => 6,
        }
    }

    /// Code lines of a read result shown before "N more lines".
    fn read_lines(self) -> usize {
        match self {
            Self::Comfortable => READ_LINES,
            Self::Compact => 40,
        }
    }

    /// Height of the scrolling block of read results.
    fn read_block_h(self) -> f32 {
        match self {
            Self::Comfortable => READ_BLOCK_MAX_H,
            Self::Compact => TOOL_LINE_H * 10.,
        }
    }

    /// Height of the scrolling block of terminal output.
    fn terminal_block_h(self) -> f32 {
        match self {
            Self::Comfortable => TERMINAL_BLOCK_MAX_H,
            Self::Compact => TOOL_LINE_H * 10.,
        }
    }

    /// Height of the scrolling block of a diff.
    fn diff_block_h(self) -> f32 {
        match self {
            Self::Comfortable => DIFF_BLOCK_MAX_H,
            Self::Compact => TOOL_LINE_H * 16.,
        }
    }

    /// Widest the transcript column and the composer grow.
    pub(super) fn column_max(self) -> f32 {
        match self {
            Self::Comfortable => CHAT_MAX,
            Self::Compact => COMPACT_CHAT_MAX,
        }
    }

    /// Horizontal padding of a transcript row, in px.
    fn row_pad(self) -> f32 {
        match self {
            Self::Comfortable => 24.,
            Self::Compact => 12.,
        }
    }

    /// A running work group with more than `.0` blocks shows only its last
    /// `.1` blocks behind a "+N previous" toggle.
    fn live_tail(self) -> (usize, usize) {
        match self {
            Self::Comfortable => (3, 2),
            Self::Compact => (2, 1),
        }
    }

    /// Copy, undo, redo and fork show while the pointer is over the turn.
    fn hover_actions(self) -> bool {
        self.is_compact()
    }

    /// The context ring, the details panel and the options panel exist.
    pub(super) fn has_panels(self) -> bool {
        !self.is_compact()
    }

    /// Lines the composer grows between.
    pub(super) fn composer_lines(self) -> (usize, usize) {
        match self {
            Self::Comfortable => (2, 12),
            // One line at rest: the placeholder, the attach button, the model
            // chip and the send button then share one centre line.
            Self::Compact => (1, 6),
        }
    }

    /// Corner radius of a surface that sits straight on the quick panel: its
    /// session rows and cards, the composer, a message bubble. The panel's
    /// 20 px less the 8 px its list rows are inset by, so the corners stay
    /// concentric with the panel's.
    pub(crate) const HUD_SURFACE_RADIUS: f32 = 12.;
    /// Corner radius of a control or chip on the quick panel: its buttons,
    /// labels, mode name and tool chips.
    pub(crate) const HUD_CONTROL_RADIUS: f32 = 8.;

    /// Corner radius of the composer's box.
    fn composer_radius(self) -> f32 {
        match self {
            Self::Comfortable => 18.,
            Self::Compact => Self::HUD_SURFACE_RADIUS,
        }
    }

    /// Corner radius of the user's message bubble.
    fn bubble_radius(self) -> f32 {
        match self {
            Self::Comfortable => 14.,
            Self::Compact => Self::HUD_SURFACE_RADIUS,
        }
    }

    /// Corner radius of a tool call's row, and of a chip.
    fn chip_radius(self) -> f32 {
        match self {
            Self::Comfortable => 8.,
            Self::Compact => Self::HUD_CONTROL_RADIUS,
        }
    }
}
/// Hover group of a tool row (status ↔ chevron swap).
const TOOL_ROW_GROUP: &str = "tool-row";

/// Virtualized transcript: a gpui `ListState` plus per-item snapshots, re-measured
/// only where an item's signature (revision, expansion, turn state) changed.
pub struct Transcript {
    pub list: ListState,
    items: Rc<RefCell<Vec<Rc<Row>>>>,
    sigs: Vec<u64>,
    /// Item keys, to recognise older history prepended above the current first item.
    keys: Vec<String>,
    session: String,
    scroll_hooked: bool,
    /// Scroll positions of the fixed-height tool blocks, by block key. They
    /// outlive re-renders (the list re-creates items) so the scrollbars can
    /// read the real overflow.
    block_scrolls: Rc<RefCell<HashMap<String, ScrollHandle>>>,
    /// Measured height of the floating composer area, so the list can pad
    /// its end and the last message can scroll clear of the composer.
    composer_h: Rc<Cell<f32>>,
    /// Previous frame's telemetry sample (only used while export is on).
    probe: Rc<RefCell<ScrollProbe>>,
    /// Parsed Markdown of the rows, kept while they are off screen.
    pub(super) md: md::Kept,
}

/// Last transcript frame seen by the telemetry sampler.
#[derive(Default)]
struct ScrollProbe {
    /// First visible row and its top edge on screen.
    anchor: Option<(usize, f32)>,
    following: bool,
    item_count: usize,
    layout_seq: u64,
    /// Session shown, for slow-frame reports.
    session: String,
    /// This frame so far: when its first row started building, rows built,
    /// and the slowest row (key, kind, work entries, ms).
    frame_started: Option<f64>,
    rows_built: usize,
    slowest: Option<(String, &'static str, usize, f64)>,
}

/// A transcript frame slower than this is reported (two 60 Hz frames).
const SLOW_FRAME_MS: f64 = 33.;

impl ScrollProbe {
    /// Row `row` was built, starting at `started` (ms).
    fn row_built(&mut self, row: &Row, started: f64) {
        let ms = crate::util::now_ms() - started;
        let (kind, entries) = match (&row.part, &row.item.kind) {
            (Part::Head, ItemKind::Work(e)) => ("work_head", e.len()),
            (Part::Block { range, .. }, _) => ("work_block", range.len()),
            (_, ItemKind::Work(e)) => ("work", e.len()),
            (_, ItemKind::User { .. }) => ("user", 0),
            (_, ItemKind::Agent { .. }) => ("reply", 0),
            (_, ItemKind::Notice { .. }) => ("notice", 0),
            (_, ItemKind::Compaction(_)) => ("compaction", 0),
            (_, ItemKind::Failure { .. }) => ("failure", 0),
            (_, ItemKind::Command { .. }) => ("command", 0),
        };
        crate::telemetry::record_row(ms, kind, entries);
        self.frame_started.get_or_insert(started);
        self.rows_built += 1;
        if self.slowest.as_ref().is_none_or(|s| ms > s.3) {
            self.slowest = Some((row.key.clone(), kind, entries, ms));
        }
    }
}

/// Frame movement beyond which content moving with the input is still a jump.
const JUMP_SLACK_PX: f32 = 40.;

/// After the transcript list's layout: record where the content is, and flag
/// frames whose visible movement disagrees with the injected scroll input.
fn sample_transcript(
    list: &ListState,
    probe: &RefCell<ScrollProbe>,
    smooth: &super::smooth_scroll::SmoothScroll,
    composer_h: f32,
) {
    let (input, gesture) = smooth.take_frame_input();
    let top = list.logical_scroll_top();
    let count = list.item_count();
    let following = list.is_following_tail();
    let offset = -f32::from(list.scroll_px_offset_for_scrollbar().y);
    let max_offset = f32::from(list.max_offset_for_scrollbar().y);
    let viewport = list.viewport_bounds();
    let anchor_top = list
        .bounds_for_item(top.item_ix)
        .map(|b| f32::from(b.top()));
    let mut p = probe.borrow_mut();
    p.layout_seq += 1;
    let layout_seq = p.layout_seq;
    // Rows built this frame: from the first one to after the list's layout
    // and prepaint (this sampler prepaints after the list).
    if let Some(started) = p.frame_started.take() {
        let frame_ms = crate::util::now_ms() - started;
        let rows = std::mem::take(&mut p.rows_built);
        let slowest = p.slowest.take();
        crate::telemetry::record_frame(frame_ms, rows);
        if frame_ms > SLOW_FRAME_MS {
            let (row_key, row_kind, row_entries, row_ms) = slowest.unwrap_or_default();
            tracing::warn!(
                session.id = p.session.as_str(),
                frame.ms = frame_ms,
                frame.rows = rows,
                row.key = row_key.as_str(),
                row.kind = row_kind,
                row.entries = row_entries,
                row.ms = row_ms,
                list.scroll_top_ix = list.logical_scroll_top().item_ix,
                list.item_count = list.item_count(),
                "slow transcript frame"
            );
        }
    }
    // Content movement of the row that was first on screen last frame, when
    // it is still laid out and no rows were inserted above it.
    let shift = p
        .anchor
        .filter(|_| p.item_count == count)
        .and_then(|(ix, was)| list.bounds_for_item(ix).map(|b| f32::from(b.top()) - was));
    let span = gesture.unwrap_or_else(tracing::Span::current);
    let engaged = following && !p.following;
    if engaged {
        crate::telemetry::record_follow_engaged();
    }
    if let Some(shift) = shift {
        crate::telemetry::record_shift(f64::from(shift));
        let against = input != 0. && shift * input < 0. && shift.abs() > 2.;
        // Content moving further than the input asked (a stalled list at an
        // edge is not a jump).
        let past = shift.abs() - input.abs() > JUMP_SLACK_PX;
        if against || past {
            let kind = if against {
                "against_input"
            } else {
                "past_input"
            };
            crate::telemetry::record_jump(kind);
            tracing::warn!(
                parent: &span,
                layout_seq,
                jump.kind = kind,
                jump.shift_px = shift,
                scroll.input_px = input,
                list.offset_px = offset,
                list.max_offset_px = max_offset,
                list.scroll_top_ix = top.item_ix,
                list.scroll_top_offset_px = f32::from(top.offset_in_item),
                list.follow_tail = following,
                list.follow_tail_engaged = engaged,
                list.item_count = count,
                list.viewport_h = f32::from(viewport.size.height),
                list.content_h = max_offset + f32::from(viewport.size.height),
                composer_h,
                "transcript scroll jump"
            );
        }
    }
    if input != 0. || shift.is_some_and(|s| s != 0.) || engaged || following != p.following {
        tracing::debug!(
            parent: &span,
            scroll.input_px = input,
            layout_seq,
            frame.shift_px = shift,
            list.content_h = max_offset + f32::from(viewport.size.height),
            list.offset_px = offset,
            list.max_offset_px = max_offset,
            list.scroll_top_ix = top.item_ix,
            list.scroll_top_offset_px = f32::from(top.offset_in_item),
            list.follow_tail = following,
            list.follow_tail_engaged = engaged,
            list.scrolled_to_end = list.is_scrolled_to_end().unwrap_or(false),
            list.item_count = count,
            list.viewport_h = f32::from(viewport.size.height),
            composer_h,
            "transcript frame"
        );
    }
    p.anchor = anchor_top.map(|t| (top.item_ix, t));
    p.following = following;
    p.item_count = count;
}

/// Per-render facts the item renderer needs besides the item itself.
struct RenderCtx {
    p: Palette,
    /// Syntax colors of the active component theme (dark/light).
    syntax: std::sync::Arc<gpui_kit::component::highlighter::HighlightTheme>,
    weak: WeakEntity<SessionPane>,
    density: Density,
    smooth_scroll: super::smooth_scroll::SmoothScroll,
    expanded: HashSet<String>,
    running: bool,
    /// Index of the first item of the current (possibly running) turn.
    last_turn_start: usize,
    /// Index of the transcript's last item: only it can still be streaming.
    last_ix: usize,
    /// Items that close a turn → (added, removed, files) of that turn's edits.
    turn_end: HashMap<usize, (usize, usize, usize)>,
    copied: Option<String>,
    block_scrolls: Rc<RefCell<HashMap<String, ScrollHandle>>>,
    /// Viewers of the expanded edit cards, by tool call id.
    diff_cards: HashMap<String, super::diff_view::DiffView>,
    /// Height of each expanded edit card's viewer, by tool call id: fitted
    /// to its diff, at most the density's diff block. Part of the row
    /// signature, so a card that changes height is measured again.
    diff_card_h: HashMap<String, Pixels>,
    /// Workspace of the session: paths inside it are shown relative.
    cwd: String,
    /// Items that close a turn → message id of that turn's user prompt.
    turn_user: HashMap<usize, String>,
    /// Workspace undo/redo can be offered now (supported, idle, nothing pending).
    undo_ready: bool,
    /// User turns a workspace undo can go back to.
    undoable: HashSet<String>,
    /// User turn that redo restores (top of the undo stack).
    redo_target: Option<String>,
    /// Turn-closing items whose turn can be forked now (supported, idle,
    /// not rolled back, with an agent-identified fork point).
    fork_points: HashSet<usize>,
    /// Turn-closing item of the turn whose diff panel is open.
    diff_open: Option<usize>,
    /// Items from this index on were rolled back by an undo (shown dimmed).
    reverted_from: Option<usize>,
    /// Agent of the open session; delegated child sessions live on it too.
    agent_id: String,
    /// The session's delegations by id ([`crate::session::SessionView::delegations`]):
    /// an acceptance's row names the delegation it merges.
    delegations: std::sync::Arc<HashMap<String, DelegationRef>>,
    /// Appearance setting: fade streamed reply and reasoning text in.
    stream_fade: bool,
    md: md::Kept,
    references: Option<md::ReferenceLinks>,
    /// The agent returns complete tool content a load shortened.
    tool_content: bool,
    /// Developer mode: message metadata, `exit 0` of shell calls.
    developer: bool,
    /// The window's rem size: text sizes and the line heights paired with
    /// them scale with it, so a change re-measures every row.
    rem: Pixels,
    /// Theme interface family ([`kit::sans_family`]), resolved once per frame:
    /// prose wraps differently per family, so a change re-measures every row.
    sans: SharedString,
    /// Theme monospace family ([`kit::mono_family`]), resolved once per frame.
    mono: SharedString,
    /// The code size over the design's 13 px ([`kit::mono_scale`]): every
    /// monospace text size and its line height scale with it (absolute, not
    /// with the rem), so a change re-measures every row. Size monospace text
    /// with [`Self::mono_px`].
    mono_scale: f32,
    /// The theme's corner radius ([`kit::radius`]), resolved once per frame.
    radius: Pixels,
}

impl RenderCtx {
    /// [`kit::mono_px`] at this frame's code size.
    fn mono_px(&self, design: f32) -> Pixels {
        kit::mono_px_at(self.mono_scale, design)
    }

    /// Tallest an edit card's diff grows before it scrolls: so many code
    /// lines, following the code size like the lines in it.
    fn diff_block_h(&self) -> Pixels {
        self.mono_px(self.density.diff_block_h())
    }

    /// Item `ix` belongs to the turn still running.
    fn live_turn(&self, ix: usize) -> bool {
        self.running && ix >= self.last_turn_start
    }

    fn block_scroll(&self, key: &str) -> ScrollHandle {
        self.block_scrolls
            .borrow_mut()
            .entry(key.to_string())
            .or_default()
            .clone()
    }

    fn sig(&self, ix: usize, item: &Item) -> u64 {
        let mut h = DefaultHasher::new();
        item.rev.hash(&mut h);
        match &item.kind {
            ItemKind::Work(entries) => {
                self.expanded.contains(&item.key).hash(&mut h);
                // Only the visible blocks' expansion shows (a running group
                // can hold thousands of hidden entries).
                let plan = WorkPlan::of(ix, item, entries, self);
                for block in plan.visible() {
                    self.hash_entries(&entries[block.clone()], &mut h);
                }
                (self.running && ix >= self.last_turn_start).hash(&mut h);
                (self.running && ix == self.last_ix).hash(&mut h);
            }
            ItemKind::User { .. } => {
                self.expanded.contains(&item.key).hash(&mut h);
                self.expanded
                    .contains(&front_matter_key(&item.key))
                    .hash(&mut h);
                self.expanded
                    .contains(&expansion_key(&item.key))
                    .hash(&mut h);
            }
            // Its details, its copy checks, and Retry (off while a turn runs).
            ItemKind::Failure { .. } => {
                self.expanded.contains(&item.key).hash(&mut h);
                self.copied
                    .as_deref()
                    .filter(|k| k.starts_with(item.key.as_str()))
                    .hash(&mut h);
                self.running.hash(&mut h);
            }
            // The output's "more" toggle and a reply card's notes are keyed
            // off the row's own key.
            ItemKind::Command { .. } => {
                let mut keys: Vec<&String> = self
                    .expanded
                    .iter()
                    .filter(|k| *k != &item.key && k.contains(item.key.as_str()))
                    .collect();
                keys.sort();
                keys.hash(&mut h);
                // A note's copy button flashes its check.
                self.copied
                    .as_deref()
                    .filter(|k| *k != item.key && k.contains(item.key.as_str()))
                    .hash(&mut h);
            }
            _ => self.expanded.contains(&item.key).hash(&mut h),
        }
        self.hash_turn(ix, item, &mut h);
        h.finish()
    }

    /// Expansion state of work entries.
    fn hash_entries(&self, entries: &[WorkEntry], h: &mut DefaultHasher) {
        for e in entries {
            self.expanded.contains(e.id()).hash(h);
            if let WorkEntry::Tool(call) = e {
                // Details, "Show N more lines" of the output and of each
                // diff file: every key naming the call (the set is small).
                let mut keys: Vec<&String> = self
                    .expanded
                    .iter()
                    .filter(|k| k.contains(call.id.as_str()))
                    .collect();
                keys.sort();
                keys.hash(h);
                // A copy button inside its card flashes its check.
                self.copied
                    .as_deref()
                    .filter(|k| k.contains(call.id.as_str()))
                    .hash(h);
                // An edit card's height follows its layout and folds.
                self.diff_card_h
                    .get(&call.id)
                    .map(|h| f32::from(*h).to_bits())
                    .hash(h);
                // An acceptance's row names its delegation once it is known.
                accepted_delegation(call, self).hash(h);
            }
        }
    }

    /// What the closing row of a turn shows besides its content: response
    /// actions, undo/redo, dimming after an undo, the copied flash, theme.
    fn hash_turn(&self, ix: usize, item: &Item, h: &mut DefaultHasher) {
        self.turn_end.get(&ix).hash(h);
        self.live_turn(ix).hash(h);
        if let Some(user) = self.turn_user.get(&ix) {
            self.undo_ready.hash(h);
            self.undoable.contains(user).hash(h);
            (self.redo_target.as_ref() == Some(user)).hash(h);
        }
        self.fork_points.contains(&ix).hash(h);
        (self.diff_open == Some(ix)).hash(h);
        self.reverted_from.is_some_and(|r| ix >= r).hash(h);
        (self.copied.as_deref() == Some(item.key.as_str())).hash(h);
        self.hash_globals(h);
    }

    /// What every row depends on: theme and agent abilities.
    fn hash_globals(&self, h: &mut DefaultHasher) {
        self.density.hash(h);
        // A pane with a palette of its own (the quick panel) can change it
        // while the rows stay: the accent follows the user's setting.
        for c in [self.p.text, self.p.accent, self.p.bg, self.p.card] {
            [c.h, c.s, c.l, c.a].map(f32::to_bits).hash(h);
        }
        (std::sync::Arc::as_ptr(&self.syntax) as usize).hash(h);
        self.tool_content.hash(h);
        self.developer.hash(h);
        // Rem and the interface and monospace families change text metrics,
        // hence wrapping and row heights, without changing any item.
        f32::from(self.rem).to_bits().hash(h);
        self.sans.hash(h);
        self.mono.hash(h);
        self.mono_scale.to_bits().hash(h);
    }

    /// Signature of one transcript row: it changes exactly when the row's
    /// content or height may.
    fn row_sig(&self, item: &Item, row: &RowSpec) -> u64 {
        let ix = row.ix;
        let ItemKind::Work(entries) = &item.kind else {
            return self.sig(ix, item);
        };
        let mut h = DefaultHasher::new();
        match &row.part {
            Part::Whole => return self.sig(ix, item),
            Part::Head => {
                // Counts and the hidden total follow the item's revision.
                ("head", item.rev).hash(&mut h);
                self.expanded.contains(&item.key).hash(&mut h);
                (self.running && ix >= self.last_turn_start).hash(&mut h);
                self.reverted_from.is_some_and(|r| ix >= r).hash(&mut h);
                self.hash_globals(&mut h);
            }
            Part::Block {
                range,
                live,
                first,
                last,
            } => {
                (range.start, range.len(), live, first, last).hash(&mut h);
                for e in &entries[range.clone()] {
                    match e {
                        // A changed call is built again with a new `uid`,
                        // which is never reused; an address can be, once
                        // the old call is freed.
                        WorkEntry::Tool(call) => (
                            call.uid,
                            std::sync::Arc::as_ptr(call) as usize,
                            call.status.as_str(),
                            call.output().len(),
                            call.truncated_result,
                            call.truncated_args,
                        )
                            .hash(&mut h),
                        WorkEntry::Thought(t) => (t.id.as_str(), t.text.len()).hash(&mut h),
                    }
                }
                self.hash_entries(&entries[range.clone()], &mut h);
                if *last {
                    self.hash_turn(ix, item, &mut h);
                } else {
                    self.reverted_from.is_some_and(|r| ix >= r).hash(&mut h);
                    self.hash_globals(&mut h);
                }
            }
        }
        h.finish()
    }
}

impl Transcript {
    pub fn new() -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(1200.));
        list.set_follow_mode(FollowMode::Tail);
        let items: Rc<RefCell<Vec<Rc<Row>>>> = Rc::default();
        let md = md::Kept::default();
        // A row whose Markdown is still parsing measures short: keep that
        // height provisional so the list neither anchors to it nor re-engages
        // tail-follow from it.
        list.set_item_measurement_readiness({
            let (items, md) = (items.clone(), md.clone());
            move |ix, cx| {
                let key = items.borrow().get(ix).map(|i| i.key.clone());
                key.is_none_or(|key| md.row_ready(&key, cx))
            }
        });
        Self {
            list,
            items,
            sigs: vec![],
            keys: vec![],
            session: String::new(),
            scroll_hooked: false,
            block_scrolls: Rc::default(),
            composer_h: Rc::new(Cell::new(0.)),
            probe: Rc::default(),
            md,
        }
    }

    fn sync(&mut self, session: &str, view: &[Item], rc: &RenderCtx) {
        let specs = transcript_rows(view, rc);
        let sigs: Vec<u64> = specs.iter().map(|r| rc.row_sig(&view[r.ix], r)).collect();
        // One snapshot per item, shared by its rows; taken only for rows
        // that changed.
        let mut snapshots: HashMap<usize, Rc<Item>> = HashMap::new();
        let mut row = |spec: &RowSpec| -> Rc<Row> {
            let item = snapshots
                .entry(spec.ix)
                .or_insert_with(|| Rc::new(view[spec.ix].clone()))
                .clone();
            Rc::new(Row {
                item,
                ix: spec.ix,
                part: spec.part.clone(),
                key: spec.key.clone(),
            })
        };
        let keys: Vec<String> = specs.iter().map(|r| r.key.clone()).collect();
        if session != self.session {
            self.session = session.to_string();
            if crate::telemetry::enabled() {
                let mut probe = self.probe.borrow_mut();
                *probe = ScrollProbe {
                    layout_seq: probe.layout_seq,
                    session: session.to_string(),
                    ..Default::default()
                };
            }
            self.block_scrolls.borrow_mut().clear();
            self.md.clear();
            *self.items.borrow_mut() = specs.iter().map(&mut row).collect();
            self.list.reset(specs.len());
            self.sigs = sigs;
            self.keys = keys;
            self.list.set_follow_mode(FollowMode::Tail);
            self.list.scroll_to_end();
            return;
        }
        // Rows kept at both ends (same key) update in place; the rows between
        // them are replaced with one splice. Older history prepended above,
        // or a large work group opening into one row per block, is a single
        // splice, so the list's scroll anchor shifts with it.
        let (old_len, new_len) = (self.keys.len(), keys.len());
        let common = old_len.min(new_len);
        let head = (0..common).take_while(|&i| self.keys[i] == keys[i]).count();
        let tail = (0..common - head)
            .take_while(|&i| self.keys[old_len - 1 - i] == keys[new_len - 1 - i])
            .count();
        let mut items = self.items.borrow_mut();
        let kept = (0..head).chain(new_len - tail..new_len);
        for new_ix in kept {
            let old_ix = if new_ix < head {
                new_ix
            } else {
                new_ix + old_len - new_len
            };
            if self.sigs[old_ix] != sigs[new_ix] {
                items[old_ix] = row(&specs[new_ix]);
                // Height changed, not identity: keep the reader's offset
                // inside a potentially tall row.
                self.list.remeasure_items(old_ix..old_ix + 1);
                crate::telemetry::record_remeasure();
            }
        }
        let (old_mid, new_mid) = (head..old_len - tail, head..new_len - tail);
        if !old_mid.is_empty() || !new_mid.is_empty() {
            let fresh: Vec<Rc<Row>> = specs[new_mid.clone()].iter().map(&mut row).collect();
            items.splice(old_mid.clone(), fresh);
            self.list.splice(old_mid, new_mid.len());
            if head == 0 && tail == old_len && old_len > 0 {
                tracing::debug!(rows = new_mid.len(), "older history rows prepended");
            }
        }
        self.sigs = sigs;
        self.keys = keys;
    }

    /// Index, in the view's items, of the item at the top of the viewport.
    pub(super) fn top_item(&self) -> usize {
        let row = self.list.logical_scroll_top().item_ix;
        self.items.borrow().get(row).map_or(0, |r| r.ix)
    }

    /// The first list row of the item `key`.
    pub(super) fn row_of_item(&self, key: &str) -> Option<usize> {
        self.items.borrow().iter().position(|r| r.item.key == key)
    }

    /// Tail-following stops when the user scrolls up and re-engages at the
    /// bottom; `is_scrolled_to_end` is `None` while items are unmeasured.
    fn at_bottom(&self) -> bool {
        self.list.is_following_tail()
    }
}

// ---------------------------------------------------------------------------
// Tool presentation

// Tool names, labels and icons follow the desktop's `session-tool-presentation.ts`.
const READ_TOOLS: [&str; 6] = [
    "read_tool",
    "get_function",
    "get_symbol",
    "index",
    "ls",
    "read_shared",
];
const READ_FILE_TOOLS: [&str; 5] = [
    "read_tool",
    "get_function",
    "get_symbol",
    "read",
    "read_shared",
];
const EDIT_TOOLS: [&str; 4] = ["edit", "multiedit", "replace_symbol", "write_file"];
const SEARCH_TOOLS: [&str; 6] = [
    "search_text",
    "glob",
    "find_references",
    "find_symbol_references",
    "mdq",
    "language_query",
];
const WEB_TOOLS: [&str; 2] = ["browse", "web_fetch"];
const TASK_TOOLS: [&str; 3] = ["create_task", "todowrite", "todoread"];

fn strip_run(value: &str) -> String {
    // The same rule the result parser uses to tell a shell call.
    crate::session::result_view::strip_run(value)
}

/// Name used for the label and icon: the ACP kind, unless it is `other` or an
/// edit whose title names a concrete edit tool (desktop `normalizeToolName`).
fn normalized_tool_name(call: &ToolCall) -> String {
    let (kind, title) = (strip_run(&call.kind), strip_run(&call.title));
    // An acceptance has kind `edit` but is no file edit: it has a row of its
    // own.
    if title == accept::TOOL || (kind == "edit" && EDIT_TOOLS.contains(&title.as_str())) {
        title
    } else if !kind.is_empty() && kind != "other" {
        kind
    } else {
        title
    }
}

/// Concrete tool name, deciding which output view to use (desktop `getSessionToolName`).
fn concrete_tool_name(call: &ToolCall) -> String {
    let (kind, title) = (strip_run(&call.kind), strip_run(&call.title));
    if title == accept::TOOL {
        return title;
    }
    if kind == "execute" || kind == "shell" {
        return kind;
    }
    if kind == "read" && !READ_TOOLS.contains(&title.as_str()) {
        return kind;
    }
    if kind == "edit" && !EDIT_TOOLS.contains(&title.as_str()) {
        return kind;
    }
    if !title.is_empty() {
        return title;
    }
    normalized_tool_name(call)
}

fn is_delegate(name: &str) -> bool {
    name == "delegate" || name == "route_delegation_to_peer"
}

/// `mcp_foo-bar.baz` → `Foo bar baz`.
fn humanize_tool_name(value: &str) -> String {
    crate::session::result_view::humanize(value)
}

fn tool_label(call: &ToolCall) -> String {
    let name = normalized_tool_name(call);
    let label = match name.as_str() {
        "shell" | "execute" => "Shell",
        "read_tool" => "Read file",
        "get_function" => "Read function",
        "get_symbol" => "Read symbol",
        "index" => "Inspect file structure",
        "ls" => "List directory",
        "read_shared" => "Read shared context",
        "edit" | "multiedit" => "Edit",
        "replace_symbol" => "Replace symbol",
        "write_file" => "Write file",
        "delete_file" => "Delete file",
        "search_text" => "Search text",
        "glob" => "Find files",
        "find_references" | "find_symbol_references" => "Find references",
        "mdq" => "Search Markdown",
        "language_query" => "Query language server",
        "browse" | "web_fetch" => "Fetch URL",
        "question" => "Ask question",
        n if is_delegate(n) => "Delegate",
        "create_task" => "Create task",
        "todowrite" => "Update tasks",
        "todoread" => "Read tasks",
        "skill" => "Load skill",
        accept::TOOL => "Accept result",
        other => return humanize_tool_name(other),
    };
    label.to_string()
}

fn tool_icon(call: &ToolCall) -> IconName {
    let name = normalized_tool_name(call);
    let n = name.as_str();
    if n == "shell" || n == "execute" {
        IconName::SquareTerminal
    } else if n == accept::TOOL {
        IconName::GitCommitHorizontal
    } else if READ_TOOLS.contains(&n) {
        IconName::Eye
    } else if EDIT_TOOLS.contains(&n) {
        IconName::FilePenLine
    } else if n == "delete_file" {
        // Desktop uses Lucide `Trash2`; the bundled set only has `Trash`.
        IconName::Trash
    } else if SEARCH_TOOLS.contains(&n) {
        IconName::Search
    } else if WEB_TOOLS.contains(&n) {
        IconName::Globe
    } else if n == "question" {
        IconName::MessageCircleQuestionMark
    } else if is_delegate(n) {
        IconName::Network
    } else if TASK_TOOLS.contains(&n) {
        IconName::ListTodo
    } else if n == "skill" {
        IconName::Sparkles
    } else {
        IconName::Wrench
    }
}

/// Whitespace collapsed, at most 110 chars (desktop `compact`).
fn compact(value: &str) -> String {
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() > 110 {
        format!("{}…", normalized.chars().take(109).collect::<String>())
    } else {
        normalized
    }
}

/// First line of a non-JSON result.
fn result_preview(output: &str) -> String {
    let t = output.trim();
    if t.starts_with('{') || t.starts_with('[') {
        return String::new();
    }
    compact(t.lines().find(|l| !l.trim().is_empty()).unwrap_or_default())
}

/// Short argument shown after the label (desktop `toolPreview`): never raw JSON.
/// `text` with paths inside the workspace `cwd` made relative (`cwd/src/a.rs`
/// → `src/a.rs`, bare `cwd` → `.`); paths outside it stay absolute.
pub(super) fn workspace_relative(text: &str, cwd: &str) -> String {
    let cwd = cwd.trim_end_matches('/');
    if cwd.len() < 2 || !cwd.starts_with('/') {
        return text.to_string();
    }
    let path_char = |c: char| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '~');
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(cwd) {
        let (before, tail) = rest.split_at(at);
        let after = &tail[cwd.len()..];
        let starts_path = !before.chars().next_back().is_some_and(path_char);
        out.push_str(before);
        match after.chars().next() {
            // `cwd/…`: drop the prefix (`cwd/` alone is the workspace itself).
            Some('/') if starts_path => {
                let inner = &after[1..];
                if inner.chars().next().is_none_or(|c| !path_char(c)) {
                    out.push('.');
                }
                rest = inner;
            }
            next if starts_path && next.is_none_or(|c| !path_char(c)) => {
                out.push('.');
                rest = after;
            }
            // Another path that merely starts with the same characters.
            _ => {
                out.push_str(cwd);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn tool_preview(call: &ToolCall, cwd: &str) -> String {
    workspace_relative(&tool_preview_raw(call), cwd)
}

fn tool_preview_raw(call: &ToolCall) -> String {
    let name = concrete_tool_name(call);
    if is_skill(call)
        && let Some(skill) = SkillContent::parse(call.output())
    {
        return skill.name.to_string();
    }
    let Some(args) = call.input.as_ref().filter(|v| v.is_object()) else {
        if let Some(location) = call.locations.first() {
            return location.clone();
        }
        // A call without a card of its own names what it was asked, never
        // its result.
        return if has_own_card(call) {
            result_preview(call.output())
        } else {
            String::new()
        };
    };
    let s = |k: &str| {
        args.get(k)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let count = |k: &str| {
        args.get(k)
            .and_then(serde_json::Value::as_array)
            .map_or(0, Vec::len)
    };
    let file = || {
        s("path")
            .or_else(|| s("filePath"))
            .or_else(|| s("file_path"))
            .or_else(|| s("file"))
    };
    let plural = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    match name.as_str() {
        "shell" | "execute" => {
            let extra: Vec<String> = args
                .get("args")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            s("command")
                .into_iter()
                .chain(extra)
                .collect::<Vec<_>>()
                .join(" ")
        }
        "search_text" => match (s("pattern"), s("include").or_else(|| s("path"))) {
            (Some(pat), Some(loc)) => format!("\"{pat}\" in {loc}"),
            (Some(pat), None) => format!("\"{pat}\""),
            (None, loc) => loc.unwrap_or_default(),
        },
        "glob" => match (s("pattern"), s("path")) {
            (Some(pat), Some(path)) => format!("{pat} in {path}"),
            (pat, path) => pat.or(path).unwrap_or_default(),
        },
        // The answers once given (`Header: A, B · …`), else the headers.
        "question" if !call.args().questions.is_empty() => question::row_summary(
            &call.args().questions,
            match call.view() {
                ResultView::Answers(answers) => Some(answers),
                _ => None,
            },
        ),
        "question" if count("questions") > 0 => plural(count("questions"), "question"),
        "todowrite" if count("todos") > 0 => plural(count("todos"), "task"),
        "create_task" => s("expected_deliverable")
            .or_else(|| s("kind"))
            .unwrap_or_default(),
        "skill" => s("name").unwrap_or_default(),
        // The row shows the delegation's objective when it knows it.
        accept::TOOL => AcceptArgs::of(args)
            .map(|a| a.short_commit())
            .unwrap_or_default(),
        "browse" | "web_fetch" => s("url").unwrap_or_default(),
        // The target is the pill at the end of the row.
        n if is_delegate(n) => s("objective").unwrap_or_default(),
        "replace_symbol" => {
            let reps = args
                .get("replacements")
                .and_then(serde_json::Value::as_array);
            let first = reps
                .and_then(|r| r.first())
                .and_then(|f| f.get("path"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            match reps.map_or(0, Vec::len) {
                n if n > 1 => format!(
                    "{} +{} more",
                    if first.is_empty() {
                        "symbols".into()
                    } else {
                        first
                    },
                    n - 1
                ),
                _ => first,
            }
        }
        "read_tool" | "read" | "read_shared" => match file().or_else(|| s("root")) {
            Some(path) => {
                let n = |k: &str| args.get(k).and_then(serde_json::Value::as_u64);
                match (
                    n("offset").filter(|o| *o > 0),
                    n("limit").filter(|l| *l > 0),
                ) {
                    (Some(o), Some(l)) => format!("{path} (lines {}-{})", o + 1, o + l),
                    (Some(o), None) => format!("{path} (lines {}+)", o + 1),
                    (None, Some(l)) => format!("{path} (first {l} lines)"),
                    (None, None) => path,
                }
            }
            None => result_preview(call.output()),
        },
        _ => file()
            .or_else(|| s("root"))
            .or_else(|| s("symbol"))
            .or_else(|| s("pattern"))
            .or_else(|| s("action"))
            .or_else(|| {
                let paths: Vec<&str> = args
                    .get("paths")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str())
                    .collect();
                (!paths.is_empty()).then(|| paths.join(", "))
            })
            // Never the result: the row names what the call was asked.
            .or_else(|| arg_preview(args))
            .unwrap_or_default(),
    }
}

/// What a row shows of arguments no rule names: the first line of the first
/// text argument, else up to three of its numbers and flags as `key: value`.
fn arg_preview(args: &serde_json::Value) -> Option<String> {
    let map = args.as_object()?;
    map.values()
        .filter_map(serde_json::Value::as_str)
        .flat_map(str::lines)
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let pairs: Vec<String> = map
                .iter()
                .filter(|(_, v)| v.is_number() || v.is_boolean())
                .take(3)
                .map(|(k, v)| format!("{k}: {v}"))
                .collect();
            (!pairs.is_empty()).then(|| pairs.join(" · "))
        })
}

fn is_shell(call: &ToolCall) -> bool {
    matches!(
        concrete_tool_name(call).as_str(),
        "shell" | "execute" | "bash"
    )
}

fn is_read(call: &ToolCall) -> bool {
    READ_FILE_TOOLS.contains(&concrete_tool_name(call).as_str())
}

fn is_skill(call: &ToolCall) -> bool {
    concrete_tool_name(call) == "skill" || normalized_tool_name(call) == "skill"
}

/// The skill tool returns an XML-like envelope, not escaped XML: markdown
/// inside `<content>` can contain arbitrary tags. Read metadata in order and
/// split the closing content tag from the end so examples stay untouched.
/// History may clip a result inside the body, leaving its metadata intact.
struct SkillContent<'a> {
    name: &'a str,
    description: &'a str,
    base_path: &'a str,
    content: &'a str,
    sample_files: Option<&'a str>,
    incomplete: bool,
}

impl<'a> SkillContent<'a> {
    fn parse(output: &'a str) -> Option<Self> {
        let output = output.trim();
        let closed = output.strip_suffix("</skill_content>");
        let inner = closed.unwrap_or(output);
        let (name, rest) = inner
            .strip_prefix("<skill_content name=\"")?
            .split_once("\">")?;
        if name.trim().is_empty() {
            return None;
        }
        let (description, rest) = rest
            .trim_start()
            .strip_prefix("<description>")?
            .split_once("</description>")?;
        let (base_path, rest) = rest
            .trim_start()
            .strip_prefix("<base_path>")?
            .split_once("</base_path>")?;
        let body = rest.trim_start().strip_prefix("<content>")?;
        let (content, sample_files) = if closed.is_some() {
            let (content, rest) = body.rsplit_once("</content>")?;
            let files = if rest.trim().is_empty() {
                None
            } else {
                Some(
                    rest.trim()
                        .strip_prefix("<sample_files>")?
                        .strip_suffix("</sample_files>")?
                        .trim_matches(['\r', '\n']),
                )
            };
            (content, files)
        } else {
            // Do not treat a closing tag in a markdown example as the wrapper's
            // end. Without the complete envelope, keep the available body intact.
            (body, None)
        };
        Some(Self {
            name: name.trim(),
            description: description.trim(),
            base_path: base_path
                .trim()
                .strip_prefix("file://")
                .unwrap_or(base_path.trim()),
            content: content.trim_matches(['\r', '\n']),
            sample_files: sample_files.filter(|s| !s.is_empty()),
            incomplete: closed.is_none(),
        })
    }
}

/// Nested disclosure inside an open tool card (skill instructions, delegation details).
fn tool_details_key(id: &str) -> String {
    format!("tool-details-{id}")
}

fn is_delegate_call(call: &ToolCall) -> bool {
    is_delegate(&concrete_tool_name(call)) || is_delegate(&normalized_tool_name(call))
}

/// A delegation's arguments: the objective and the expected output up front,
/// the rest behind a disclosure.
#[derive(Debug, PartialEq)]
struct DelegateBrief {
    target: Option<String>,
    objective: String,
    /// What the delegate is to hand back, when the brief says.
    expected_output: Option<String>,
    /// Remaining arguments as (label, text), in the order the agent sent them.
    details: Vec<(String, String)>,
}

impl DelegateBrief {
    fn parse(call: &ToolCall) -> Option<Self> {
        if !is_delegate_call(call) {
            return None;
        }
        let args = call.input.as_ref()?.as_object()?;
        let text = |v: &serde_json::Value| match v {
            serde_json::Value::String(s) => s.trim().to_string(),
            other => serde_json::to_string_pretty(other).unwrap_or_default(),
        };
        let target = ["target_agent_id", "peer"]
            .iter()
            .filter_map(|k| args.get(*k).map(text))
            .find(|t| !t.is_empty());
        let objective = args.get("objective").map(text).unwrap_or_default();
        let expected_output = args
            .get("expected_output")
            .map(text)
            .filter(|t| !t.is_empty() && t != "null");
        let details = args
            .iter()
            .filter(|(k, _)| {
                !matches!(
                    k.as_str(),
                    "target_agent_id" | "peer" | "objective" | "expected_output"
                )
            })
            .map(|(k, v)| (humanize_tool_name(k), text(v)))
            .filter(|(_, t)| !t.is_empty() && t != "null")
            .collect();
        Some(Self {
            target,
            objective,
            expected_output,
            details,
        })
    }
}

/// URL fetches (`browse`, `web_fetch`, or the ACP `fetch` kind).
fn is_fetch(call: &ToolCall) -> bool {
    strip_run(&call.kind) == "fetch"
        || WEB_TOOLS.contains(&concrete_tool_name(call).as_str())
        || WEB_TOOLS.contains(&normalized_tool_name(call).as_str())
}

/// The URL a fetch asked for.
fn fetch_url(call: &ToolCall) -> Option<String> {
    let url = call.input.as_ref()?.get("url")?.as_str()?.trim();
    (!url.is_empty()).then(|| url.to_string())
}

/// Byte ranges of `http(s)://` links in `text`, without trailing punctuation
/// or the brackets and quotes around them (markdown `[a](url)`, `<url>`).
fn link_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(off) = text[at..].find("http") {
        let start = at + off;
        let rest = &text[start..];
        let scheme = ["https://", "http://"]
            .into_iter()
            .find(|s| rest.starts_with(s))
            .map(str::len);
        let glued = text[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        let Some(scheme) = scheme.filter(|_| !glued) else {
            at = start + 4;
            continue;
        };
        let len = rest
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`' | ')' | ']' | '}')
            })
            .unwrap_or(rest.len());
        let mut end = start + len;
        while end > start + scheme && text[..end].ends_with(['.', ',', ';', ':', '!', '?']) {
            end -= 1;
        }
        if end > start + scheme {
            out.push(start..end);
        }
        at = start + len.max(4);
    }
    out
}

/// `text` with its links underlined in the accent color, opening on click.
fn linked_text(id: impl Into<ElementId>, text: String, p: &Palette) -> InteractiveText {
    let ranges = link_ranges(&text);
    let urls: Vec<String> = ranges.iter().map(|r| text[r.clone()].to_string()).collect();
    let link = HighlightStyle {
        color: Some(p.accent),
        underline: Some(UnderlineStyle {
            thickness: px(1.),
            color: Some(p.accent.opacity(0.6)),
            ..Default::default()
        }),
        ..Default::default()
    };
    let styled = StyledText::new(text).with_highlights(ranges.iter().map(|r| (r.clone(), link)));
    InteractiveText::new(id, styled).on_click(ranges, move |ix, _, cx| {
        if let Some(url) = urls.get(ix) {
            cx.open_url(url);
        }
    })
}

/// The first `cap` lines of `text` (see [`more_lines`]).
fn clipped(text: &str, cap: usize) -> String {
    match text.match_indices('\n').nth(cap.saturating_sub(1)) {
        Some((end, _)) if cap > 0 => text[..end].trim_end().to_string(),
        _ => text.trim_end().to_string(),
    }
}

/// Expanded-state key of a block's "Show N more lines".
fn more_key(key: &str) -> String {
    format!("{key}#more")
}

/// Lines block `key` shows: `max`, or all once its rest is shown.
fn line_cap(key: &str, max: usize, rc: &RenderCtx) -> usize {
    if rc.expanded.contains(&more_key(key)) {
        usize::MAX
    } else {
        max
    }
}

/// "Show N more lines" under a block cut at `max` of its `total` lines, or
/// "Show fewer lines" once it shows them all (desktop shows results whole).
fn more_lines(key: &str, total: usize, max: usize, rc: &RenderCtx) -> Option<AnyElement> {
    if total <= max {
        return None;
    }
    let p = &rc.p;
    let more = more_key(key);
    let open = rc.expanded.contains(&more);
    let hover = p.card_hover.opacity(0.55);
    let weak = rc.weak.clone();
    let row = h_flex()
        .id(SharedString::from(format!("more-{key}")))
        .gap_1p5()
        .px_3()
        .py_1()
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .text_xs()
        .text_color(p.dim)
        .child(kit::icon(
            if open {
                IconName::ChevronsUp
            } else {
                IconName::ChevronsDown
            },
            12.,
            p.dim,
        ))
        .child(if open {
            "Show fewer lines".to_string()
        } else {
            let hidden = total - max;
            format!(
                "Show {hidden} more {}",
                if hidden == 1 { "line" } else { "lines" }
            )
        })
        .on_click(move |_, _, cx| toggle_expanded(&weak, more.clone(), cx));
    Some(if open {
        row.into_any_element()
    } else {
        ReadingQuip::new(format!("more-{key}"), row, p.dim).into_any_element()
    })
}

/// Fade of the [`ReadingQuip`]: slower than hover chrome, so it drifts in.
const QUIP_FADE_IN_MS: f64 = 260.;
const QUIP_FADE_OUT_MS: f64 = 200.;

/// A "Show N more lines" row that, while hovered, fades in a small quip on
/// its right asking whether anyone still reads all that code.
#[derive(IntoElement)]
pub(super) struct ReadingQuip {
    key: String,
    row: Stateful<Div>,
    color: Hsla,
}

impl ReadingQuip {
    pub(super) fn new(key: impl Into<String>, row: Stateful<Div>, color: Hsla) -> Self {
        Self {
            key: key.into(),
            row,
            color,
        }
    }
}

impl RenderOnce for ReadingQuip {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let fade = window.use_keyed_state(
            SharedString::from(format!("{}-quip", self.key)),
            cx,
            |_, _| kit::Fade::default(),
        );
        let opacity = kit::fade_opacity_ms(&fade, QUIP_FADE_IN_MS, QUIP_FADE_OUT_MS, window, cx);
        let weak = fade.downgrade();
        let key = self.key.clone();
        self.row
            .debug_selector(move || format!("{key}-row"))
            .on_hover(move |hovered, _, cx| {
                let reduce = cx.reduce_motion();
                let _ = weak.update(cx, |f, cx| {
                    if f.show(*hovered, crate::util::now_ms(), reduce) {
                        cx.notify();
                    }
                });
            })
            .child(div().flex_1())
            .when(opacity > 0., |el| {
                el.child(
                    div()
                        .debug_selector(|| "reading-quip".into())
                        .flex_none()
                        .italic()
                        .text_color(self.color)
                        .opacity(opacity)
                        .child("Are you going to read this?"),
                )
            })
    }
}

/// A text block cut at `max` lines, with its "Show N more lines".
fn clipped_with_more(
    key: &str,
    text: &str,
    max: usize,
    rc: &RenderCtx,
) -> (String, Option<AnyElement>) {
    let total = text.trim_end().lines().count();
    (
        clipped(text, line_cap(key, max, rc)),
        more_lines(key, total, max, rc),
    )
}

/// A prompt that failed, as a card under it (like the old desktop app's): a
/// calm warning tone, the title by kind, the provider's own words with the
/// model, a hint for what to do, the raw error behind "Details", then
/// Retry, Dismiss, and the two copies (message; message with details).
fn render_failure(
    item: &Item,
    client_prompt_id: &str,
    failure: &crate::session::failure::PromptFailure,
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    let key = item.key.clone();
    let open = rc.expanded.contains(&key);
    let tone = p.warn;
    let copy_btn = |which: &'static str, label: &'static str, text: String| {
        let copy_key = format!("{key}#{which}");
        let copied = rc.copied.as_deref() == Some(copy_key.as_str());
        let weak = rc.weak.clone();
        // Two copies side by side: each says which it is.
        kit::flat_btn(
            SharedString::from(format!("failure-copy-{which}-{key}")),
            true,
            true,
            p,
        )
        .text_xs()
        .text_color(p.muted)
        .child(kit::icon(
            if copied {
                IconName::Check
            } else {
                IconName::Copy
            },
            12.,
            p.muted,
        ))
        .child(if copied { "Copied" } else { label })
        .debug_selector(move || format!("failure-copy-{which}"))
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            let key = copy_key.clone();
            let _ = weak.update(cx, |this, cx| this.flash_copied(key, cx));
        })
    };
    let retry = {
        let (weak, id) = (rc.weak.clone(), client_prompt_id.to_owned());
        let enabled = !rc.running;
        let btn = if failure.retryable {
            kit::action_btn("failure-retry", enabled, true, p)
        } else {
            kit::flat_btn("failure-retry", enabled, true, p)
        };
        btn.debug_selector(|| "failure-retry".into())
            .child(kit::icon(
                IconName::RotateCcw,
                13.,
                if failure.retryable { p.text } else { p.muted },
            ))
            .child("Retry")
            .when(enabled, |el| {
                el.on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.retry_failed(&id, cx));
                })
            })
    };
    let dismiss = {
        let (weak, id) = (rc.weak.clone(), client_prompt_id.to_owned());
        kit::flat_btn("failure-dismiss", true, true, p)
            .debug_selector(|| "failure-dismiss".into())
            .child("Dismiss")
            .on_click(move |_, _, cx| {
                let _ = weak.update(cx, |this, cx| this.dismiss_failure(&id, cx));
            })
    };
    let details_toggle = {
        let (weak, toggle) = (rc.weak.clone(), key.clone());
        h_flex()
            .id(SharedString::from(format!("failure-details-{key}")))
            .debug_selector(|| "failure-details-toggle".into())
            .gap_1()
            .cursor_pointer()
            .text_xs()
            .text_color(p.dim)
            .hover(|s| s.text_color(p.muted))
            .child(kit::icon(
                if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                12.,
                p.dim,
            ))
            .child("Details")
            .on_click(move |_, _, cx| toggle_expanded(&weak, toggle.clone(), cx))
    };
    let model = match (&failure.model, &failure.provider) {
        (Some(model), Some(provider)) => Some(format!("{model} · {provider}")),
        (Some(model), None) => Some(model.clone()),
        (None, Some(provider)) => Some(provider.clone()),
        (None, None) => None,
    };
    h_flex()
        .debug_selector(|| "prompt-failure".into())
        .w_full()
        .items_start()
        .gap_3()
        .px_4()
        .py_3()
        .rounded(px(12.))
        .bg(tone.opacity(0.07))
        .border_1()
        .border_color(tone.opacity(0.22))
        .child(
            div()
                .pt(px(1.))
                .child(kit::icon(IconName::TriangleAlert, 16., tone)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .child(
                    h_flex()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .font_semibold()
                                .child(failure.title()),
                        )
                        .children(model.map(|m| {
                            div()
                                .flex_none()
                                .text_xs()
                                .font_family(rc.mono.clone())
                                .text_color(p.dim)
                                .child(m)
                        })),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(p.text)
                        .whitespace_normal()
                        .child(failure.summary()),
                )
                .children(
                    failure
                        .kind
                        .hint()
                        .map(|hint| div().text_xs().text_color(p.muted).child(hint)),
                )
                .child(details_toggle)
                .when(open, |el| {
                    el.child(
                        code_block(failure.details.clone(), p, &rc.mono, rc.mono_scale)
                            .debug_selector(|| "failure-details".into()),
                    )
                })
                .child(
                    h_flex()
                        .pt_1()
                        .gap_2()
                        .child(retry)
                        .child(dismiss)
                        .child(div().flex_1())
                        .child(copy_btn("message", "Copy", failure.clipboard(false)))
                        .child(copy_btn(
                            "details",
                            "Copy with details",
                            failure.clipboard(true),
                        )),
                ),
        )
        .into_any_element()
}

fn code_block(text: String, p: &Palette, mono: &SharedString, scale: f32) -> Div {
    div()
        .w_full()
        .px_3()
        .py_2()
        .rounded(px(8.))
        .bg(p.bg)
        .border_1()
        .border_color(p.border)
        .font_family(mono.clone())
        .text_size(kit::mono_px_at(scale, CODE_PX))
        .text_color(p.muted)
        // An empty child would still take a line (an empty first row).
        .when(!text.is_empty(), |el| el.child(text))
}

/// Height of each edit card's viewer: fitted to its diff, at most the
/// density's diff block, which then scrolls.
fn diff_card_heights(
    cards: &HashMap<String, super::diff_view::DiffView>,
    expanded: &HashSet<String>,
    density: Density,
    window: &Window,
    cx: &App,
) -> HashMap<String, Pixels> {
    let max = kit::mono_px_at(kit::mono_scale(cx), density.diff_block_h());
    cards
        .iter()
        .map(|(id, view)| {
            // Wrapped lines take as many rows as they wrap to, which the
            // viewer counts; a card that grows past the block scrolls in it.
            let wrapped = expanded.contains(&tool_cards::wrap_key(id));
            (id.clone(), view.card_height(wrapped, window, cx).min(max))
        })
        .collect()
}

/// The edit card's diff: the shared viewer, as tall as the diff up to the
/// density's diff block, which then scrolls. The tool card attached to the
/// header draws the frame and the one fill, so the viewer paints neither
/// (design D7). Every file shows under its own header;
/// a single file is already named by the tool row.
fn render_diff_card(call: &ToolCall, rc: &RenderCtx) -> Div {
    // As tall as the diff, up to the density's block, which scrolls.
    let height = rc
        .diff_card_h
        .get(&call.id)
        .copied()
        .unwrap_or_else(|| rc.diff_block_h());
    let selector = format!("diff-card-{}", call.id);
    let wrap_id = tool_cards::wrap_key(&call.id);
    let wrapped = rc.expanded.contains(&wrap_id);
    let body = match rc.diff_cards.get(&call.id) {
        Some(view) => div()
            .relative()
            .w_full()
            .h(height)
            .debug_selector(move || selector)
            .child(super::diff_view::PinRem::new(
                view.element(&rc.p, rc.mono.clone(), rc.mono_px(CODE_PX), true, wrapped)
                    .size_full(),
            ))
            // Whether the lines scroll sideways follows the card's width.
            .child(view.width_probe(rc.weak.clone()))
            .into_any_element(),
        // The viewer is made when the card expands; this frame has none yet.
        None => div().w_full().h(height).into_any_element(),
    };
    // The shell card's footer, with the wrap toggle alone.
    let weak = rc.weak.clone();
    let footer = h_flex()
        .debug_selector(|| "diff-footer".into())
        .w_full()
        .gap_2()
        .px_3()
        .py_0p5()
        .border_t_1()
        .border_color(rc.p.border)
        .text_xs()
        .text_color(rc.p.dim)
        .child(div().flex_1())
        .child(
            kit::icon_button(
                SharedString::from(format!("diff-wrap-{}", call.id)),
                IconName::TextWrap,
                if wrapped {
                    "Do not wrap lines"
                } else {
                    "Wrap lines"
                },
            )
            .xsmall()
            .selected(wrapped)
            .on_click(move |_, _, cx| toggle_expanded(&weak, wrap_id.clone(), cx)),
        );
    v_flex().w_full().child(body).child(footer)
}

/// The call has a card of its own (diff, shell, read, fetch, search hits,
/// paths, outline, skill, delegate); every other call is drawn by the
/// generic card (`tool_cards::tool_card`), unknown or failed skill results
/// too. Both attach to the tool row when it opens.
fn has_own_card(call: &ToolCall) -> bool {
    !call.diffs.is_empty()
        || (matches!(call.view(), ResultView::Patch(_)) && !call.failed())
        || is_shell(call)
        || is_read(call)
        || is_fetch(call)
        || (!call.failed()
            && matches!(
                call.view(),
                ResultView::Search(_) | ResultView::Outline(_) | ResultView::Paths(_)
            ))
        || (is_skill(call) && !call.failed() && SkillContent::parse(call.output()).is_some())
        || (!call.failed() && DelegateBrief::parse(call).is_some())
        || matches!(call.view(), ResultView::Accept(_))
        || is_question(call)
}

/// A `question` call whose questions could be read: it has a card of its
/// own, also while it waits and when it was declined.
fn is_question(call: &ToolCall) -> bool {
    !call.args().questions.is_empty()
        && (normalized_tool_name(call) == question::TOOL
            || concrete_tool_name(call) == question::TOOL)
}

/// A `question` call the user declined or cancelled: their choice, not an
/// error.
fn questions_declined(call: &ToolCall) -> bool {
    matches!(
        call.view(),
        ResultView::Answers(AnswersView::Declined | AnswersView::Cancelled)
    )
}

/// The delegation an `accept_delegation_result` call names, when the session
/// knows it (its child session reported it).
fn accepted_delegation<'a>(call: &ToolCall, rc: &'a RenderCtx) -> Option<&'a DelegationRef> {
    if strip_run(&call.title) != accept::TOOL {
        return None;
    }
    rc.delegations
        .get(&AcceptArgs::of(call.input.as_ref()?)?.delegation_id)
}

/// The call ended without doing what it was asked: it failed, or an
/// acceptance integrated nothing.
fn needs_attention(call: &ToolCall) -> bool {
    (call.failed() && !questions_declined(call))
        || matches!(call.view(), ResultView::Accept(view) if view.needs_attention())
}

/// Frame of a borderless output block inside an attached tool card.
fn flat_frame(p: &Palette, mono: &SharedString, scale: f32) -> Div {
    div()
        .w_full()
        .px_3()
        .py_2()
        .font_family(mono.clone())
        .text_size(kit::mono_px_at(scale, CODE_PX))
        .line_height(kit::mono_px_at(scale, TOOL_LINE_H))
        .text_color(p.muted)
}

/// Borderless output block inside an attached tool card: `text`, a
/// selectable text per line.
fn flat_text(text: &str, p: &Palette, mono: &SharedString, scale: f32) -> Div {
    flat_frame(p, mono, scale).children(
        text.lines()
            .map(|line| super::selectable::text(line.to_owned())),
    )
}

/// First line of an attached card (the shell command, the fetched URL):
/// a dim prefix, the full value, and the desktop's thin rule
/// (`.session-tool-terminal-command-line::after`) under it.
fn card_heading(
    prefix: &'static str,
    value: impl IntoElement,
    p: &Palette,
    mono: &SharedString,
    scale: f32,
) -> Div {
    v_flex()
        .w_full()
        .child(
            h_flex()
                .items_start()
                .gap_2()
                .px_3()
                .pt_2()
                .font_family(mono.clone())
                .text_size(kit::mono_px_at(scale, CODE_PX))
                .child(div().flex_none().text_color(p.dim).child(prefix))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_semibold()
                        .text_color(p.text.opacity(0.88))
                        .child(value),
                ),
        )
        .child(
            div()
                .w_full()
                .px(px(17.6))
                .pt(px(6.4))
                .child(div().w_full().h(px(1.)).bg(p.dim.opacity(0.35))),
        )
}

/// Fixed-height scroll block of an attached card, with always-visible
/// scrollbars on the axes that overflow (none when the content fits).
///
/// It also keeps the wheel to itself while it can scroll on that axis (CSS
/// `overscroll-behavior: contain`, as in the desktop): GPUI bubbles the wheel
/// to every scroll container under the pointer, so the transcript would
/// otherwise scroll too. Its own scroll listener is registered after this one
/// and runs first. The overflow comes from the scroll handle, i.e. the real
/// layout, so blocks that fit let the wheel through to the transcript.
fn scroll_area(
    key: String,
    max_h: f32,
    axis: ScrollbarAxis,
    child: impl IntoElement,
    rc: &RenderCtx,
) -> FadingScroll {
    let handle = rc.block_scroll(&key);
    let watch = handle.clone();
    let area = div()
        .id(SharedString::from(key.clone()))
        .w_full()
        // The blocks hold code and are so many code lines tall: they follow
        // the code size, like the lines in them.
        .max_h(rc.mono_px(max_h))
        .track_scroll(&handle)
        .map(|el| match axis {
            ScrollbarAxis::Vertical => el.overflow_y_scroll(),
            ScrollbarAxis::Horizontal => el.overflow_x_scroll(),
            ScrollbarAxis::Both => el.overflow_scroll(),
        })
        .on_scroll(move |ev, _, cx| {
            let (d, max) = (ev.delta.pixel_delta(px(16.)), watch.max_offset());
            if (d.y != px(0.) && max.y > px(0.)) || (d.x != px(0.) && max.x > px(0.)) {
                cx.stop_propagation();
            }
        })
        .child(child);
    let area = rc
        .smooth_scroll
        .region(SharedString::from(key.clone()), area)
        .into_any_element();
    let bar = Scrollbar::new(&handle)
        .id(SharedString::from(format!("{key}-bar")))
        .axis(axis)
        .mode(ScrollbarMode::Always)
        .viewport_from_layout();
    FadingScroll {
        key,
        area,
        bar: Some(bar),
    }
}

/// A scroll block whose scrollbars fade in while the pointer is anywhere over
/// it and fade out when it leaves (the library's own Hover mode only reacts
/// to the thin bar itself, and switches without easing).
#[derive(IntoElement)]
struct FadingScroll {
    key: String,
    area: AnyElement,
    bar: Option<Scrollbar>,
}

impl RenderOnce for FadingScroll {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let fade = window.use_keyed_state(
            SharedString::from(format!("{}-fade", self.key)),
            cx,
            |_, _| kit::Fade::default(),
        );
        let opacity = kit::fade_opacity(&fade, window, cx);
        let weak = fade.downgrade();
        div()
            .id(SharedString::from(format!("{}-wrap", self.key)))
            .relative()
            .w_full()
            .on_hover(move |hovered, _, cx| {
                let reduce = cx.reduce_motion();
                let _ = weak.update(cx, |f, cx| {
                    if f.show(*hovered, crate::util::now_ms(), reduce) {
                        cx.notify();
                    }
                });
            })
            .child(self.area)
            .children(
                self.bar
                    .take()
                    .map(|bar| div().absolute().inset_0().opacity(opacity).child(bar)),
            )
    }
}

fn flat_note(text: &'static str, p: &Palette) -> Div {
    div().px_3().py_2().text_xs().text_color(p.dim).child(text)
}

/// Skill metadata stays visible when the tool card is open; the long markdown
/// instructions use a second disclosure, like the compaction summary.
fn render_skill_content(call: &ToolCall, skill: &SkillContent<'_>, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    let key = tool_details_key(&call.id);
    let open = rc.expanded.contains(&key);
    let weak = rc.weak.clone();
    let copy_label = if skill.incomplete {
        "Copy available skill instructions"
    } else {
        "Copy skill instructions"
    };
    v_flex()
        .min_w_0()
        .gap_3()
        .p_3()
        .when(!skill.description.is_empty(), |el| {
            el.child(
                div()
                    .text_sm()
                    .text_color(p.muted)
                    .child(super::selectable::text(skill.description.to_string())),
            )
        })
        .when(!skill.base_path.is_empty(), |el| {
            el.child(
                v_flex()
                    .gap_1()
                    .text_xs()
                    .child(div().text_color(p.dim).child("Location"))
                    .child(
                        div()
                            .font_family(rc.mono.clone())
                            .text_color(p.muted)
                            .child(super::selectable::text(skill.base_path.to_string())),
                    ),
            )
        })
        .when_some(skill.sample_files, |el, files| {
            el.child(
                v_flex()
                    .gap_1()
                    .text_xs()
                    .child(div().text_color(p.dim).child("Sample files"))
                    .child(
                        div()
                            .font_family(rc.mono.clone())
                            .text_color(p.muted)
                            .child(super::selectable::text(files.to_string())),
                    ),
            )
        })
        .when(skill.incomplete, |el| {
            el.child(div().text_xs().text_color(p.dim).child(
                "This skill result is incomplete. Only the available instructions are shown.",
            ))
        })
        .map(|el| {
            if skill.content.trim().is_empty() {
                return el.child(div().text_xs().text_color(p.dim).child("No instructions."));
            }
            el.child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        kit::button(kit::keyed("skill-toggle", call.id.clone()))
                            .ghost()
                            .xsmall()
                            .label(if open {
                                "Hide instructions"
                            } else {
                                "Show instructions"
                            })
                            .icon(if open {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .on_click(move |_, _, cx| toggle_expanded(&weak, key.clone(), cx)),
                    )
                    .child(
                        Clipboard::new(kit::keyed("skill-copy", call.id.clone()))
                            .value(skill.content.to_string())
                            .accessibility_label(copy_label)
                            .tooltip(copy_label)
                            .xsmall(),
                    ),
            )
            .when(open, |el| {
                el.child(
                    div()
                        .min_w_0()
                        .p_4()
                        .rounded_lg()
                        .bg(p.card)
                        .text_sm()
                        .child(rc.md.markdown(
                            format!("skill-md-{}", call.id),
                            skill.content.to_string(),
                            p,
                        )),
                )
            })
        })
}

/// Delegation card: the objective and the expected output, with context,
/// constraints and the rest of the brief behind a disclosure. The result is
/// a generic "queued" notice and is not shown.
fn render_delegate_content(call: &ToolCall, brief: &DelegateBrief, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    let key = tool_details_key(&call.id);
    let open = rc.expanded.contains(&key);
    let weak = rc.weak.clone();
    v_flex()
        .min_w_0()
        .gap_3()
        .p_3()
        .child(if brief.objective.is_empty() {
            div()
                .text_sm()
                .text_color(p.dim)
                .child("No objective.")
                .into_any_element()
        } else {
            div()
                .min_w_0()
                .text_sm()
                .child(rc.md.markdown(
                    format!("delegate-objective-{}", call.id),
                    brief.objective.clone(),
                    p,
                ))
                .into_any_element()
        })
        .when_some(brief.expected_output.clone(), |el, expected| {
            el.child(
                v_flex()
                    .debug_selector(|| "delegate-expected".into())
                    .gap_1()
                    .child(div().text_xs().text_color(p.dim).child("Expected output"))
                    .child(div().min_w_0().text_sm().child(rc.md.markdown(
                        format!("delegate-expected-{}", call.id),
                        expected,
                        p,
                    ))),
            )
        })
        .when(!brief.details.is_empty(), |el| {
            el.child(
                h_flex().debug_selector(|| "delegate-toggle".into()).child(
                    kit::button(kit::keyed("delegate-toggle", call.id.clone()))
                        .ghost()
                        .xsmall()
                        .label(if open { "Hide details" } else { "Show details" })
                        .icon(if open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .on_click(move |_, _, cx| toggle_expanded(&weak, key.clone(), cx)),
                ),
            )
            .when(open, |el| {
                el.children(brief.details.iter().enumerate().map(|(ix, (label, text))| {
                    v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(p.dim).child(label.clone()))
                        .child(div().min_w_0().text_sm().child(rc.md.markdown(
                            format!("delegate-detail-{}-{ix}", call.id),
                            text.clone(),
                            p,
                        )))
                }))
            })
        })
}

/// What a delegate pill tells about its delegation: a link once the child
/// session exists, otherwise the stage the agent reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PillState {
    /// The child session is known: the pill opens it.
    Linked,
    /// The delegation waits for one of its session's delegation slots.
    Queued,
    /// The delegation holds a slot and its child session is not created yet.
    Starting,
    /// Nothing to open and no stage (an agent that does not report one, or a
    /// delegation that ended without a child).
    Inert,
}

impl PillState {
    fn of(call: &ToolCall) -> Self {
        if call.child_session.is_some() {
            return Self::Linked;
        }
        match call.delegation_stage.as_deref() {
            Some("queued") => Self::Queued,
            Some("executing") => Self::Starting,
            _ => Self::Inert,
        }
    }

    /// The icon and text of a pill for `target`.
    fn mark(self, target: &str) -> (IconName, String) {
        match self {
            Self::Queued => (IconName::Clock, format!("{target} · queued")),
            Self::Starting => (IconName::Hourglass, format!("{target} · starting")),
            Self::Linked | Self::Inert => (IconName::ArrowUpRight, target.to_owned()),
        }
    }

    /// The tooltip of a pill: only a queued one explains itself.
    fn tip(self) -> Option<&'static str> {
        (self == Self::Queued).then_some(QUEUED_PILL_TIP)
    }
}

/// Tooltip of a queued pill.
const QUEUED_PILL_TIP: &str = "Waiting for a free delegation slot. This session runs at most \
     [agent.delegation] max_parallel delegations at a time.";

/// Desktop `session-tool-session-pill`: icon + delegate name. Once the agent
/// reports the child session the pill opens it; before that it says whether
/// the delegation is queued or starting, and a click on it does nothing (it
/// does not toggle the card either).
fn delegate_pill(call: &ToolCall, target: String, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let state = PillState::of(call);
    let (icon, label) = state.mark(&target);
    let selector = format!("delegate-pill-{}", call.id);
    let pill = h_flex()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .flex_none()
        .gap_1()
        .px_2()
        .py(px(1.))
        .rounded_full()
        .bg(p.chip)
        .font_family(rc.mono.clone())
        .text_size(rc.mono_px(12.))
        .text_color(p.muted)
        .child(kit::icon(icon, 12., p.muted))
        .child(label);
    let Some(child) = call.child_session.clone() else {
        // No link: no hover state or pointer. Swallow the press and the click
        // so the header's toggle does not run from the pill; the rest of the
        // row still toggles.
        return pill
            .when_some(state.tip(), |el, tip| {
                el.tooltip(move |window, cx| kit::wrap_tip(tip).build(window, cx))
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .into_any_element();
    };
    link_pill(pill, target, child, rc)
}

/// A delegate pill that opens `child`, the delegate's session: the delegate
/// row's linked pill, on another row (an acceptance of its result).
fn child_pill(selector: String, target: String, child: String, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let pill = h_flex()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .flex_none()
        .gap_1()
        .px_2()
        .py(px(1.))
        .rounded_full()
        .bg(p.chip)
        .font_family(rc.mono.clone())
        .text_size(rc.mono_px(12.))
        .text_color(p.muted)
        .child(kit::icon(IconName::ArrowUpRight, 12., p.muted))
        .child(target.clone());
    link_pill(pill, target, child, rc)
}

/// `pill`, opening the session `child` of the delegate `target` on click.
fn link_pill(pill: Stateful<Div>, target: String, child: String, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let (hover_bg, hover_fg) = (p.card_hover, p.text);
    let tip = format!("Open {target}");
    let (weak, agent) = (rc.weak.clone(), rc.agent_id.clone());
    pill.cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
        // The rest of the row toggles the card; the pill only navigates.
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = weak.update(cx, |this, cx| this.open_child(&agent, &child, cx));
        })
        .into_any_element()
}

/// Body of an attached tool card, flush with the header.
fn attached_content(call: &ToolCall, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    if !has_own_card(call) {
        return tool_cards::tool_card(call, rc);
    }
    if is_question(call) {
        return tool_cards::question_card(call, rc);
    }
    if is_skill(call)
        && !call.failed()
        && let Some(skill) = SkillContent::parse(call.output())
    {
        return render_skill_content(call, &skill, rc);
    }
    if !call.failed()
        && let Some(brief) = DelegateBrief::parse(call)
    {
        return render_delegate_content(call, &brief, rc);
    }
    let output = call.output();
    let body = v_flex().w_full();
    if matches!(call.view(), ResultView::Patch(_)) && !call.failed() {
        return body.child(render_diff_card(call, rc));
    }
    if !call.diffs.is_empty() {
        return body.child(render_diff_card(call, rc)).when(
            call.failed() && !output.trim().is_empty(),
            |el| {
                let (text, more) =
                    clipped_with_more(&call.id, output, rc.density.output_lines(), rc);
                el.child(
                    flat_text(&text, p, &rc.mono, rc.mono_scale)
                        .border_t_1()
                        .border_color(p.border)
                        .text_color(p.danger),
                )
                .children(more)
            },
        );
    }
    if !call.failed() {
        match call.view() {
            ResultView::Search(search) => return tool_cards::search_attached(call, search, rc),
            ResultView::Outline(outline) => {
                return tool_cards::outline_attached(call, outline, rc);
            }
            ResultView::Paths(paths) => return tool_cards::paths_attached(call, paths, rc),
            ResultView::Accept(view) => return tool_cards::accept_card(call, view, rc),
            _ => {}
        }
    }
    if is_shell(call) {
        // The header shows the command truncated; the full one heads the output.
        return match call.view() {
            ResultView::Shell(shell) => tool_cards::shell_card(call, shell, rc),
            // No envelope: a result that is not the shell's JSON, or an
            // error, as text.
            _ => body
                .children(tool_cards::shell_heading(call, rc))
                .child(shell_plain(call, rc)),
        };
    }
    if is_fetch(call) {
        // The URL is the (clickable) row header; the parameters only repeat
        // it, so the card shows just the page, with clickable links.
        let id = &call.id;
        return body.child(if output.trim().is_empty() {
            flat_note(
                if call.running() {
                    "Fetching…"
                } else {
                    "No content."
                },
                p,
            )
            .into_any_element()
        } else {
            let (text, more) = clipped_with_more(id, output, rc.density.read_lines(), rc);
            let block = flat_frame(p, &rc.mono, rc.mono_scale)
                .when(call.failed(), |el| el.text_color(p.danger))
                // A line with a link keeps the link's click; the others
                // select and copy.
                .children(
                    text.lines()
                        .enumerate()
                        .map(|(ix, line)| {
                            if link_ranges(line).is_empty() {
                                super::selectable::text(line.to_owned()).into_any_element()
                            } else {
                                linked_text(
                                    SharedString::from(format!("fetch-out-{id}-{ix}")),
                                    line.to_owned(),
                                    p,
                                )
                                .into_any_element()
                            }
                        })
                        .collect::<Vec<_>>(),
                );
            v_flex()
                .w_full()
                .child(scroll_area(
                    format!("fetch-scroll-{id}"),
                    rc.density.read_block_h(),
                    ScrollbarAxis::Vertical,
                    block,
                    rc,
                ))
                .children(more)
                .into_any_element()
        });
    }
    if output.trim().is_empty() {
        return body.child(flat_note(
            if call.running() {
                "Waiting for read output…"
            } else {
                "No read output available."
            },
            p,
        ));
    }
    if call.failed() {
        let (text, more) = clipped_with_more(&call.id, output, rc.density.output_lines(), rc);
        return body
            .child(flat_text(&text, p, &rc.mono, rc.mono_scale).text_color(p.danger))
            .children(more);
    }
    let path = call.summary();
    let code = super::code::read_output(
        &format!("read-{}", call.id),
        output,
        Some(path.as_str()).filter(|s| !s.is_empty()),
        line_cap(&call.id, rc.density.read_lines(), rc),
        true,
        &rc.syntax,
        p,
        &rc.mono,
        rc.mono_scale,
    );
    body.child(scroll_area(
        format!("read-scroll-{}", call.id),
        rc.density.read_block_h(),
        ScrollbarAxis::Vertical,
        code,
        rc,
    ))
    .children(more_lines(
        &call.id,
        super::code::read_line_count(output),
        rc.density.read_lines(),
        rc,
    ))
}

/// A shell call's result that is not the JSON envelope (an error, or a
/// result of an older agent): its text, coloured by the terminal sequences.
fn shell_plain(call: &ToolCall, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    // A view other than text (a result the parser shaped before the call
    // was known as a shell call) still shows its output, as text.
    let parsed;
    let text = match call.view() {
        ResultView::Text(text) => &text.styled,
        _ => {
            parsed = crate::session::ansi::StyledText::parse(call.output());
            &parsed
        }
    };
    if text.is_empty() {
        return flat_note(
            if call.running() {
                "Waiting for output…"
            } else {
                "No output."
            },
            p,
        )
        .into_any_element();
    }
    let max = rc.density.output_lines();
    let cap = line_cap(&call.id, max, rc);
    let block = flat_frame(p, &rc.mono, rc.mono_scale)
        .when(call.failed(), |el| el.text_color(p.danger))
        .children((0..text.line_count().min(cap)).map(|ix| tool_cards::ansi_line(text, ix, p)));
    v_flex()
        .w_full()
        .child(scroll_area(
            format!("term-{}", call.id),
            rc.density.terminal_block_h(),
            ScrollbarAxis::Vertical,
            block,
            rc,
        ))
        .children(more_lines(&call.id, text.line_count(), max, rc))
        .into_any_element()
}

/// `expanded` key of a user message's front-matter panel.
fn front_matter_key(item_key: &str) -> String {
    format!("front-matter:{item_key}")
}

/// Expansion key of a prompt command's "Show prompt" toggle.
fn expansion_key(item_key: &str) -> String {
    format!("expansion:{item_key}")
}

/// The prompt a slash command expanded to: what the model received. Plain
/// text in the mono face, under the bubble.
fn render_expansion(item_key: &str, expansion: &str, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    div()
        .id(SharedString::from(format!("uexpansion-{item_key}")))
        .debug_selector(|| "user-command-expansion".into())
        .min_w_0()
        .px_3p5()
        .py_2()
        .rounded(px(10.))
        .bg(p.card)
        .border_1()
        .border_color(p.border)
        .font_family(rc.mono.clone())
        .text_size(rc.mono_px(12.))
        .text_color(p.muted)
        .child(expansion.to_owned())
        .into_any_element()
}

/// Front matter of a user message as highlighted YAML, with its own copy
/// button (desktop `SessionMessageMetadata`).
fn render_front_matter(
    item_key: &str,
    front: &crate::util::FrontMatter,
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    // A fenced YAML block in the transcript's Markdown: the native code
    // block gives selection, highlighting and the header copy button, as
    // in replies. The fence outruns any backtick run in the YAML.
    let source = fenced("yaml", front.yaml.trim_end());
    // Width comes from the column shared with the message bubble.
    v_flex()
        .w_full()
        .min_w_0()
        .gap_1()
        .child(div().text_xs().text_color(p.dim).child("Message metadata"))
        .child(div().min_w_0().text_sm().child(rc.md.markdown(
            format!("ufm-md-{item_key}"),
            source,
            p,
        )))
        .into_any_element()
}

/// `code` as a Markdown fenced block whose fence outruns any backtick run
/// inside it, so the code cannot close it early.
fn fenced(lang: &str, code: &str) -> String {
    let longest = code.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat((longest + 1).max(3));
    format!("{fence}{lang}\n{code}\n{fence}")
}

fn toggle_expanded(weak: &WeakEntity<SessionPane>, key: String, cx: &mut App) {
    let _ = weak.update(cx, |this, cx| {
        // Inspecting a block is a reading action, not new content to follow.
        this.transcript.list.pause_following_tail();
        if !this.expanded.remove(&key) {
            this.expanded.insert(key);
        }
        cx.notify();
    });
}

/// Left-bordered, indented detail area under a reasoning row (desktop
/// `.session-tool-content`).
fn detail_well(p: &Palette) -> Div {
    div()
        .ml(px(28.))
        .mt_1()
        .mb_2()
        .pl_3()
        .border_l_1()
        .border_color(p.border.opacity(0.8))
}

/// Fill and border of the pills of the activity dock (the activity bar, the
/// waiting-messages bubble, the scroll-to-latest button). Over a material they
/// are faint pills like the composer under them: `chip` with a `border`
/// hairline, and no glow (there is no page colour to glow with). Otherwise
/// they are `bg` with the halo shadows, which the caller adds, so the border
/// is `None`.
fn dock_fill(p: &Palette, glass: bool) -> (Hsla, Option<Hsla>) {
    if glass {
        (p.chip, Some(p.border))
    } else {
        (p.bg, None)
    }
}

/// Frame of an attached tool card, and the card's **only fill**.
///
/// Over a translucent palette (the quick panel over a material) every layer
/// that paints `p.bg` darkens the material again, so the blocks inside the
/// card (`FadingScroll`, `flat_frame`, `flat_note`, `card_heading`, the flat
/// code card) paint nothing and let this fill show through. Do not add a
/// background to them.
fn tool_card_frame(p: &Palette) -> Div {
    v_flex()
        .mt_1()
        .mb_2()
        .rounded(px(8.))
        .border_1()
        .border_color(p.border.opacity(0.8))
        .overflow_hidden()
        .bg(p.bg)
}

#[expect(
    clippy::too_many_lines,
    reason = "split pending: restructure-gpui-large-modules"
)]
fn render_tool(call: &ToolCall, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let hover = p.card_hover.opacity(0.55);
    let open = rc.expanded.contains(&call.id);
    let expandable =
        !call.diffs.is_empty() || !call.output().trim().is_empty() || !call.args().rows.is_empty();
    let status: AnyElement = if call.running() {
        kit::spinner(
            SharedString::from(format!("tspin-{}", call.id)),
            13.,
            p.running,
        )
        .into_any_element()
    } else if needs_attention(call) {
        // Yellow like the desktop's `.session-tool-status-failed` and the
        // group's failed count; an acceptance that integrated nothing too.
        kit::icon(IconName::TriangleAlert, 13., p.running).into_any_element()
    } else if questions_declined(call) {
        // Declined questions: a quiet mark, not a failure.
        kit::icon(IconName::CircleOff, 13., p.dim).into_any_element()
    } else {
        kit::icon(IconName::Check, 13., p.success).into_any_element()
    };
    // A clean exit is noise except to developers (desktop `terminalExitCode`).
    let exit = call.exit_code().filter(|c| *c != 0 || rc.developer);
    let (adds, dels) = call.stats;
    let (id, weak) = (call.id.clone(), rc.weak.clone());
    // Every call opens as a card attached to its row: its own card, or the
    // generic one, under the same header strip.
    let attached = open && expandable;
    let generic = !has_own_card(call);
    let accepted = accepted_delegation(call, rc);
    // Opening an edit whose arguments a load shortened fetches them, so its
    // diff can be built (desktop `editNeedsFullArguments`).
    let fetch_args = !open
        && rc.tool_content
        && call.is_edit()
        && call.truncated_args.is_some()
        && call.fetch.is_none();
    let strip = (open && expandable)
        .then(|| truncation_strip(call, rc))
        .flatten();
    let row_selector = format!("tool-row-{}", call.id);
    // The HUD shows a tool call as a one-line chip: a faint white fill that
    // is as wide as its text, with no border (design D15).
    let chip = rc.density.is_compact() && !attached;
    let row = h_flex()
        .id(SharedString::from(format!("tool-{}", call.id)))
        .debug_selector(move || row_selector)
        .gap_2()
        .px_1p5()
        .min_h(px(if rc.density.is_compact() { 26. } else { 29. }))
        .when(!attached, |el| el.rounded(px(rc.density.chip_radius())))
        .when(chip, |el| el.bg(p.chip).max_w_full())
        // Open + attached: the row becomes the card's header strip.
        .when(attached, |el| {
            el.bg(p.card.opacity(0.88))
                .border_b_1()
                .border_color(p.border.opacity(0.8))
        })
        .when(expandable, |el| {
            el.cursor_pointer().hover(move |s| s.bg(hover))
        })
        .text_xs()
        .child(
            div()
                .w(px(20.))
                .flex_none()
                .flex()
                .justify_center()
                .child(kit::icon(tool_icon(call), 14., p.dim)),
        )
        .child(
            div()
                .flex_none()
                .font_medium()
                .text_color(p.text.opacity(0.88))
                .child(tool_label(call)),
        )
        .child(match fetch_url(call).filter(|_| is_fetch(call)) {
            // A fetch's URL opens in the browser; the rest of the row toggles.
            Some(url) => h_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .id(SharedString::from(format!("fetch-link-{}", call.id)))
                        .min_w_0()
                        .truncate()
                        .font_family(rc.mono.clone())
                        .text_color(p.dim)
                        .cursor_pointer()
                        .hover(|s| s.underline())
                        .child(compact(&url))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            cx.open_url(&url);
                        }),
                )
                .into_any_element(),
            None => div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(rc.mono.clone())
                .text_color(p.dim)
                .child(compact(&match accepted.and_then(|d| d.objective.clone()) {
                    // An acceptance names the delegation it merges.
                    Some(objective) => objective,
                    None => tool_preview(call, &rc.cwd),
                }))
                .into_any_element(),
        })
        // An acceptance's delegate (the pill opens its session), the result
        // it merges when the subtitle is the objective, and its outcome.
        .when_some(
            accepted.and_then(|d| Some((d, d.agent.clone()?))),
            |el, (d, agent)| {
                el.child(child_pill(
                    format!("accept-pill-{}", call.id),
                    agent,
                    d.child_session.clone(),
                    rc,
                ))
            },
        )
        .when_some(
            accepted
                .filter(|d| d.objective.is_some())
                .and(call.input.as_ref().and_then(AcceptArgs::of)),
            |el, args| {
                el.child(
                    div()
                        .flex_none()
                        .font_family(rc.mono.clone())
                        .text_color(p.dim)
                        .child(args.short_commit()),
                )
            },
        )
        // A question waiting for the user, or how they left it.
        .when_some(
            is_question(call)
                .then(|| match call.view() {
                    _ if call.running() => Some(("waiting for you", p.running)),
                    ResultView::Answers(AnswersView::Declined) => Some(("declined", p.dim)),
                    ResultView::Answers(AnswersView::Cancelled) => Some(("cancelled", p.dim)),
                    _ => None,
                })
                .flatten(),
            |el, (note, tone)| {
                let selector = format!("tool-meta-{}", call.id);
                el.child(
                    div()
                        .flex_none()
                        .font_family(rc.mono.clone())
                        .text_color(tone)
                        .debug_selector(move || selector)
                        .child(note),
                )
            },
        )
        .when_some(
            match call.view() {
                ResultView::Accept(view) => Some(view),
                _ => None,
            },
            |el, view| {
                let selector = format!("tool-meta-{}", call.id);
                el.child(
                    div()
                        .flex_none()
                        .font_family(rc.mono.clone())
                        .text_color(if view.needs_attention() {
                            p.running
                        } else {
                            p.dim
                        })
                        .debug_selector(move || selector)
                        .child(view.row_note()),
                )
            },
        )
        .when(adds > 0 || dels > 0, |el| {
            el.child(
                h_flex()
                    .gap_1()
                    .font_family(rc.mono.clone())
                    .when(adds > 0, |el| {
                        el.child(div().text_color(p.success).child(format!("+{adds}")))
                    })
                    .when(dels > 0, |el| {
                        el.child(div().text_color(p.danger).child(format!("-{dels}")))
                    }),
            )
        })
        // A generic call's result size, where an edit shows its line counts.
        .when_some(
            generic.then(|| tool_cards::result_meta(call)).flatten(),
            |el, meta| {
                let selector = format!("tool-meta-{}", call.id);
                el.child(
                    div()
                        .flex_none()
                        .font_family(rc.mono.clone())
                        .text_color(p.dim)
                        .debug_selector(move || selector)
                        .child(meta),
                )
            },
        )
        .when_some(exit, |el, code| {
            let selector = format!("tool-exit-{}", call.id);
            el.child(
                if code == 0 {
                    kit::chip("exit 0", p)
                } else {
                    kit::tone_chip(format!("exit {code}"), p.danger)
                }
                .debug_selector(move || selector),
            )
        })
        // The delegate's name lives only here (desktop session pill); once the
        // child session is known, the pill opens it.
        .when_some(
            DelegateBrief::parse(call).and_then(|b| b.target),
            |el, target| el.child(delegate_pill(call, target, rc)),
        )
        // The trailing slot shows the status; hovering an expandable row swaps
        // it for the expand chevron, in the same place.
        .map(|el| {
            if !expandable {
                el.child(status)
            } else {
                el.group(TOOL_ROW_GROUP)
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .size(px(13.))
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .group_hover(TOOL_ROW_GROUP, |s| s.invisible())
                                    .child(status),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .invisible()
                                    .group_hover(TOOL_ROW_GROUP, |s| s.visible())
                                    .child(kit::icon(
                                        if open {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        },
                                        13.,
                                        p.dim,
                                    )),
                            ),
                    )
                    .on_click(move |_, _, cx| {
                        toggle_expanded(&weak, id.clone(), cx);
                        if fetch_args {
                            let id = id.clone();
                            let _ = weak.update(cx, |this, cx| {
                                this.load_tool_content(&id, "arguments", cx)
                            });
                        }
                    })
            }
        });
    let card_selector = format!("tool-card-{}", call.id);
    if attached {
        return tool_card_frame(p)
            .debug_selector(move || card_selector)
            .child(row)
            .children(strip)
            // The card's text selects and copies as one piece.
            .child(super::selectable::block(
                SharedString::from(format!("sel-{}", call.id)),
                attached_content(call, rc),
            ))
            // GPUI clips children to rectangles, so tinted diff rows would show
            // square corners past the rounded border: paint the transcript
            // background over them (inner radius = 8 - 1px border). The
            // border itself paints after the children, on top.
            .child(kit::corner_mask(7., p.bg))
            .into_any_element();
    }
    // Collapsed, a failed call shows a line of its error under the row.
    let preview = (!open)
        .then(|| {
            tool_cards::shell_preview(call, rc)
                .or_else(|| tool_cards::accept_preview(call, rc))
                .or_else(|| {
                    generic
                        .then(|| tool_cards::error_preview(call, rc))
                        .flatten()
                })
        })
        .flatten();
    v_flex()
        .when(rc.density.is_compact(), |el| el.items_start())
        .child(row)
        .children(preview)
        .into_any_element()
}

/// "Output shortened" with "Show full output" (desktop
/// `session-tool-truncated`): a windowed load cut this call's result or
/// arguments, and the agent can return them whole.
fn truncation_strip(call: &ToolCall, rc: &RenderCtx) -> Option<AnyElement> {
    use crate::session::ContentFetch;

    let (part, bytes, noun) = match (call.truncated_result, call.truncated_args) {
        (Some(bytes), _) => ("result", bytes, "output"),
        (None, Some(bytes)) => ("arguments", bytes, "parameters"),
        (None, None) => return None,
    };
    let p = &rc.p;
    let id = call.id.clone();
    let weak = rc.weak.clone();
    let load = move |id: String| {
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let id = id.clone();
            let _ = weak.update(cx, |this, cx| this.load_tool_content(&id, part, cx));
        }
    };
    let action: AnyElement = match &call.fetch {
        Some(ContentFetch::Loading(_)) => h_flex()
            .gap_1p5()
            .child(kit::spinner(
                SharedString::from(format!("tc-spin-{}", call.id)),
                12.,
                p.muted,
            ))
            .child(format!("Loading full {noun}…"))
            .into_any_element(),
        _ if !rc.tool_content => div().into_any_element(),
        Some(ContentFetch::Failed(_)) => kit::flat_btn(
            SharedString::from(format!("tc-retry-{}", call.id)),
            true,
            true,
            p,
        )
        .h(px(24.))
        .child("Try again")
        .on_click(load(id))
        .into_any_element(),
        None => kit::flat_btn(
            SharedString::from(format!("tc-load-{}", call.id)),
            true,
            true,
            p,
        )
        .h(px(24.))
        .child(kit::icon(IconName::ChevronsDown, 13., p.text))
        .child(format!("Show full {noun}"))
        .on_click(load(id))
        .into_any_element(),
    };
    let error = match &call.fetch {
        Some(ContentFetch::Failed(error)) => Some(error.clone()),
        _ => None,
    };
    Some(
        v_flex()
            .gap_1()
            .px_2p5()
            .py_1p5()
            .text_xs()
            .text_color(p.muted)
            .child(
                h_flex()
                    .gap_2()
                    .child(kit::icon(IconName::Scissors, 12., p.dim))
                    .child(div().flex_1().min_w_0().child(format!(
                        "{} shortened · {} in full",
                        if part == "result" {
                            "Output"
                        } else {
                            "Parameters"
                        },
                        crate::util::human_size(bytes)
                    )))
                    .child(action),
            )
            .children(error.map(|e| div().text_color(p.danger).child(e)))
            .into_any_element(),
    )
}

/// Longest reasoning title, in chars (desktop `previewMaxLength`).
const REASONING_TITLE_MAX: usize = 122;
/// Source bytes parsed for a raw-reasoning title; the title only shows its start.
const REASONING_TITLE_SOURCE: usize = 2048;

/// Plain-text title of a reasoning entry, without markdown syntax.
fn reasoning_title(text: &str) -> String {
    let mut end = text.len().min(REASONING_TITLE_SOURCE);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let plain = md::plain_text(&text[..end]);
    if plain.chars().count() > REASONING_TITLE_MAX {
        let cut: String = plain.chars().take(REASONING_TITLE_MAX - 3).collect();
        format!("{cut}...")
    } else {
        plain
    }
}

/// Splits work entries into tools and reasoning blocks, as `start..end`
/// ranges: consecutive summary thoughts form one block, any other thought is
/// a block of its own (desktop `groupConsecutiveReasoning`).
fn work_blocks(entries: &[WorkEntry]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        let joins = match e {
            WorkEntry::Thought(t) if t.is_summary() => out.last().is_some_and(|b| {
                entries[b.clone()]
                    .iter()
                    .all(|x| matches!(x, WorkEntry::Thought(r) if r.is_summary()))
            }),
            _ => false,
        };
        match out.last_mut() {
            Some(last) if joins => last.end = i + 1,
            _ => out.push(i..i + 1),
        }
    }
    out
}

/// Expanded work groups with more visible blocks than this become one
/// transcript row per block, so the list builds and lays out only the
/// blocks on screen.
const SPLIT_BLOCKS: usize = 12;

/// How a work group shows: its blocks, the visible ones, and its header.
struct WorkPlan {
    /// A settled turn's group: a summary row, open or closed.
    settled: bool,
    open: bool,
    /// Blocks a running group shows whole; more are folded to its tail.
    collapse_above: usize,
    blocks: Vec<Range<usize>>,
    /// Blocks shown: `blocks[visible_from..]` (none for a closed summary).
    visible_from: usize,
    /// The last visible block is the live end of a running turn.
    live_tail: bool,
}

impl WorkPlan {
    fn of(ix: usize, item: &Item, entries: &[WorkEntry], rc: &RenderCtx) -> Self {
        let settled = !(rc.running && ix >= rc.last_turn_start);
        let open = rc.expanded.contains(&item.key);
        let blocks = work_blocks(entries);
        let (collapse_above, tail) = rc.density.live_tail();
        // Summary runs show as one block, so collapsing counts blocks, not entries.
        let visible_from = if settled && !open {
            blocks.len()
        } else if settled || open || blocks.len() <= collapse_above {
            0
        } else {
            blocks.len() - tail
        };
        Self {
            settled,
            open,
            collapse_above,
            visible_from,
            live_tail: rc.running && ix == rc.last_ix,
            blocks,
        }
    }

    fn visible(&self) -> &[Range<usize>] {
        &self.blocks[self.visible_from..]
    }

    fn hidden(&self) -> usize {
        if self.settled { 0 } else { self.visible_from }
    }

    /// A header row: the settled summary, or the running group's toggle.
    fn has_header(&self) -> bool {
        self.settled || self.hidden() > 0 || self.open && self.blocks.len() > self.collapse_above
    }

    fn split(&self) -> bool {
        self.visible().len() > SPLIT_BLOCKS
    }
}

/// A reasoning block (desktop `SessionReasoningBlock`). A run of provider
/// summaries is titled by the latest one and opens as a `-` list; a single
/// summary is a plain row. Raw reasoning opens as markdown.
fn render_reasoning(thoughts: &[&Thought], live: bool, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let Some(first) = thoughts.first() else {
        return div().into_any_element();
    };
    let id = first.id.as_str();
    let hover = p.card_hover.opacity(0.55);
    let summary_run = thoughts.iter().all(|t| t.is_summary());
    let expandable = !summary_run || thoughts.len() > 1;
    let open = expandable && rc.expanded.contains(id);
    let title = thoughts
        .iter()
        .rev()
        .map(|t| reasoning_title(&t.text))
        .find(|t| !t.is_empty())
        .unwrap_or_else(|| "Thinking".into());
    let (key, weak) = (id.to_string(), rc.weak.clone());
    let row = h_flex()
        .id(SharedString::from(format!("thought-{id}")))
        .gap_2()
        .px_1p5()
        .min_h(px(29.))
        .rounded(px(8.))
        .text_xs()
        .child(
            div()
                .w(px(20.))
                .flex_none()
                .flex()
                .justify_center()
                .child(if live {
                    kit::spinner(SharedString::from(format!("thspin-{id}")), 13., p.running)
                        .into_any_element()
                } else {
                    kit::icon(IconName::Sparkles, 14., p.dim).into_any_element()
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_medium()
                .text_color(p.muted)
                .child(title),
        )
        .when(expandable, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(kit::icon(
                    if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    },
                    13.,
                    p.dim,
                ))
                .on_click(move |_, _, cx| toggle_expanded(&weak, key.clone(), cx))
        });
    if !open {
        return row.into_any_element();
    }
    let body = if summary_run {
        // Desktop `.session-reasoning-summary-list`: one `-` line per summary.
        v_flex()
            .gap_0p5()
            .children(thoughts.iter().map(|t| {
                h_flex()
                    .items_start()
                    .gap_1p5()
                    .child(div().flex_none().child("-"))
                    .child(div().flex_1().min_w_0().child(rc.md.markdown(
                        format!("th-md-{}", t.id),
                        t.text.trim().to_string(),
                        p,
                    )))
            }))
            .into_any_element()
    } else {
        v_flex()
            .gap_2()
            .children(thoughts.iter().map(|t| {
                rc.md
                    .markdown(format!("th-md-{}", t.id), t.text.trim().to_string(), p)
                    .motion(md::stream_motion(rc.stream_fade))
            }))
            .into_any_element()
    };
    v_flex()
        .child(row)
        .child(
            detail_well(p)
                .opacity(0.78)
                .text_xs()
                .text_color(p.muted)
                .child(body),
        )
        .into_any_element()
}

/// A whole work group in one row: its header and visible blocks.
fn render_work(ix: usize, item: &Item, entries: &[WorkEntry], rc: &RenderCtx) -> AnyElement {
    let plan = WorkPlan::of(ix, item, entries, rc);
    let visible = plan.visible();
    let n = visible.len();
    v_flex()
        .w_full()
        .children(work_header(item, entries, &plan, rc))
        .children(visible.iter().enumerate().map(|(i, block)| {
            render_block(&entries[block.clone()], plan.live_tail && i + 1 == n, rc)
        }))
        .into_any_element()
}

/// One block of a work group: a tool call or a run of reasoning. `live`:
/// the last block of a running turn (only it can still stream).
fn render_block(entries: &[WorkEntry], live: bool, rc: &RenderCtx) -> AnyElement {
    match entries {
        [WorkEntry::Tool(call)] => render_tool(call, rc),
        _ => {
            let thoughts: Vec<&Thought> = entries
                .iter()
                .filter_map(|e| match e {
                    WorkEntry::Thought(t) => Some(t),
                    WorkEntry::Tool(_) => None,
                })
                .collect();
            render_reasoning(&thoughts, live, rc)
        }
    }
}

/// Header of a work group: the settled turn's summary (closed or open), or
/// the running group's "+N previous work entries" / "Show fewer" toggle.
fn work_header(
    item: &Item,
    entries: &[WorkEntry],
    plan: &WorkPlan,
    rc: &RenderCtx,
) -> Option<AnyElement> {
    if !plan.has_header() {
        return None;
    }
    let p = &rc.p;
    let (key, weak) = (item.key.clone(), rc.weak.clone());
    let hover = p.card_hover.opacity(0.55);
    let id = SharedString::from(format!("work-{}", item.key));
    if !plan.settled {
        let hidden = plan.hidden();
        return Some(
            h_flex()
                .id(id)
                .gap_1p5()
                .px_1p5()
                .py_1()
                .rounded(px(8.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .text_xs()
                .text_color(p.dim)
                .child(kit::icon(
                    if plan.open {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    },
                    12.,
                    p.dim,
                ))
                .child(if plan.open {
                    "Show fewer work entries".to_string()
                } else {
                    format!(
                        "+{hidden} previous work {}",
                        if hidden == 1 { "entry" } else { "entries" }
                    )
                })
                .on_click(move |_, _, cx| toggle_expanded(&weak, key.clone(), cx))
                .into_any_element(),
        );
    }
    let tools = entries
        .iter()
        .filter(|e| matches!(e, WorkEntry::Tool(_)))
        .count();
    // Counted as the rows warn: a refused acceptance does, a declined
    // question does not.
    let failed = entries
        .iter()
        .filter(|e| matches!(e, WorkEntry::Tool(c) if needs_attention(c)))
        .count();
    let thoughts = entries.len() - tools;
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    let mut parts = Vec::new();
    if tools > 0 {
        parts.push(plural(tools, "tool call"));
    }
    if thoughts > 0 {
        parts.push(plural(thoughts, "reasoning step"));
    }
    let summary = if parts.is_empty() {
        "Worked".to_string()
    } else {
        format!("Worked through {}", parts.join(" and "))
    };
    Some(
        h_flex()
            .id(id)
            .gap_2()
            .px_1p5()
            .min_h(px(29.))
            .rounded(px(8.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .text_xs()
            .child(
                div()
                    .w(px(20.))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .child(kit::icon(IconName::Wrench, 14., p.dim)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_medium()
                    .text_color(p.muted)
                    .child(summary),
            )
            .when(failed > 0 && !plan.open, |el| {
                el.child(
                    h_flex()
                        .debug_selector(|| "work-attention".into())
                        .gap_1()
                        // Yellow like the desktop app (`--status-running`); the
                        // icon says what the count is.
                        .text_color(p.running)
                        .child(kit::icon(IconName::TriangleAlert, 12., p.running))
                        .child(failed.to_string()),
                )
            })
            .child(kit::icon(
                if plan.open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                13.,
                p.dim,
            ))
            .on_click(move |_, _, cx| toggle_expanded(&weak, key.clone(), cx))
            .into_any_element(),
    )
}

/// Hover group of the turn a compact pane shows its response actions for.
fn turn_group(ix: usize) -> SharedString {
    SharedString::from(format!("turn-{ix}"))
}

/// Copy / change-stats row under the last block of a turn (desktop "response actions").
fn turn_actions(
    ix: usize,
    item: &Item,
    stats: (usize, usize, usize),
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    let copied = rc.copied.as_deref() == Some(item.key.as_str());
    let (adds, dels, files) = stats;
    let key = item.key.clone();
    let weak = rc.weak.clone();
    let user = rc.turn_user.get(&ix).filter(|_| rc.undo_ready);
    let undo_to = user.filter(|u| rc.undoable.contains(*u)).cloned();
    let redo = user.is_some_and(|u| rc.redo_target.as_ref() == Some(u));
    let fork = rc.fork_points.contains(&ix);
    let diff_open = rc.diff_open == Some(ix);
    let live = rc.live_turn(ix);
    // Compact: the buttons wait for the pointer over the turn (the change
    // pill stays, it is information).
    let hover_only = rc.density.hover_actions() && !copied;
    let buttons = h_flex()
        .gap_1()
        .when(!live, |el| {
            el.child(
                kit::icon_button(
                    SharedString::from(format!("copy-{}", item.key)),
                    if copied {
                        IconName::Check
                    } else {
                        IconName::Copy
                    },
                    if copied { "Copied" } else { "Copy response" },
                )
                .xsmall()
                .on_click(move |_, _, cx| {
                    let key = key.clone();
                    let _ = weak.update(cx, |this, cx| this.copy_turn(ix, key, cx));
                }),
            )
        })
        .when_some(undo_to, |el, message_id| {
            let weak = rc.weak.clone();
            el.child(
                kit::icon_button(
                    SharedString::from(format!("undo-{}", item.key)),
                    IconName::Undo2,
                    "Undo workspace to this prompt",
                )
                .xsmall()
                .on_click(move |_, _, cx| {
                    let message_id = message_id.clone();
                    let _ = weak.update(cx, |this, cx| this.request_undo(message_id, cx));
                }),
            )
        })
        .when(redo, |el| {
            let weak = rc.weak.clone();
            el.child(
                kit::icon_button(
                    SharedString::from(format!("redo-{}", item.key)),
                    IconName::Redo2,
                    "Redo workspace changes for this turn",
                )
                .xsmall()
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.redo(cx));
                }),
            )
        })
        .when(fork, |el| {
            let weak = rc.weak.clone();
            el.child(
                kit::icon_button(
                    SharedString::from(format!("fork-{}", item.key)),
                    IconName::GitFork,
                    "Fork into a new session from this response",
                )
                .xsmall()
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |_, cx| cx.emit(SessionPaneEvent::Fork { end: ix }));
                }),
            )
        })
        .when(hover_only, |el| {
            el.invisible().group_hover(turn_group(ix), |s| s.visible())
        });
    h_flex()
        .gap_1()
        .pl_1()
        .pt_0p5()
        .text_color(p.muted)
        .child(buttons)
        .child(div().flex_1())
        .when(adds > 0 || dels > 0, |el| {
            // Desktop `.session-turn-diff-pill`: 0.28rem/0.5rem padding,
            // 0.68rem mono at line-height 1, 0.35rem gap, 13px icon. It
            // opens (and closes) the turn diff panel.
            let (weak, hover) = (rc.weak.clone(), p.card_hover);
            let plural = |n: usize, one: &str, many: &str| {
                format!("{n} {}", if n == 1 { one } else { many })
            };
            let tip = format!(
                "Turn changes: {} added, {} deleted{}",
                plural(adds, "line", "lines"),
                plural(dels, "line", "lines"),
                if files > 0 {
                    format!(", {} changed", plural(files, "file", "files"))
                } else {
                    String::new()
                }
            );
            el.child(
                h_flex()
                    .id(SharedString::from(format!("diff-pill-{}", item.key)))
                    .debug_selector(|| format!("diff-pill-{ix}"))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .when(diff_open, |el| el.bg(hover))
                    .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
                    .on_mouse_down(MouseButton::Left, kit::claim_press)
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| this.toggle_turn_diff(ix, cx));
                    })
                    .flex_none()
                    .gap(px(5.6))
                    .px(px(8.))
                    .py(px(4.5))
                    .rounded_full()
                    .bg(p.chip)
                    .font_family(rc.mono.clone())
                    .text_size(rc.mono_px(10.9))
                    .line_height(rc.mono_px(10.9))
                    .font_semibold()
                    .text_color(p.dim)
                    .child(kit::icon(IconName::Diff, 13., p.dim))
                    .when(files > 0, |el| {
                        el.child(div().text_color(p.muted).child(files.to_string()))
                    })
                    .child(div().text_color(p.success).child(format!("+{adds}")))
                    .when(dels > 0, |el| {
                        el.child(div().text_color(p.danger).child(format!("-{dels}")))
                    })
                    // Desktop: the arrow turns around, in the accent, while open.
                    .child(if diff_open {
                        kit::icon(IconName::ArrowDownLeft, 12., p.accent)
                    } else {
                        kit::icon(IconName::ArrowUpRight, 12., p.dim)
                    }),
            )
        })
        .into_any_element()
}

/// Image thumbnail or file card for an attachment of a user message (desktop
/// `SessionAttachmentPreview`).
fn render_user_attachment(key: &str, ix: usize, a: &UserAttachment, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let tip = match a.size {
        Some(size) => format!("{} · {}", a.name, human_size(size)),
        None => a.name.clone(),
    };
    let id = SharedString::from(format!("uatt-{key}-{ix}"));
    let image = super::preview::user_attachment_image(a);
    let frame = div()
        .id(id)
        .flex_none()
        .rounded(px(10.))
        .border_1()
        .border_color(p.border)
        .bg(p.card)
        .overflow_hidden()
        .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx));
    match image {
        // Click opens the lightbox over every image of the session.
        Some(image) => {
            let (weak, key, hover) = (rc.weak.clone(), key.to_string(), p.accent);
            frame
                .size(px(48.))
                .cursor_pointer()
                .hover(move |s| s.border_color(hover))
                .on_click(move |_, _window, cx| {
                    let _ = weak.update(cx, |this, cx| this.open_chat_image(&key, ix, cx));
                })
                .child(
                    img(image)
                        .size_full()
                        .rounded(px(9.))
                        .object_fit(ObjectFit::Cover),
                )
                .into_any_element()
        }
        None => frame
            .h_flex()
            .gap_2()
            .px_2p5()
            .py_1p5()
            .max_w(px(240.))
            .text_xs()
            .child(kit::icon(
                if a.is_image() {
                    IconName::Image
                } else {
                    IconName::FileText
                },
                14.,
                p.muted,
            ))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_medium()
                    .child(a.name.clone()),
            )
            .when_some(a.size, |el, size| {
                el.child(div().flex_none().text_color(p.dim).child(human_size(size)))
            })
            .into_any_element(),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "split pending: restructure-gpui-large-modules"
)]
fn render_item(ix: usize, item: &Item, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    // Response actions appear once the turn has settled, like the desktop app.
    let actions = turn_actions_of(ix, rc);
    let body = match &item.kind {
        ItemKind::User {
            text,
            attachments,
            local,
            command,
        } => {
            let copied = rc.copied.as_deref() == Some(item.key.as_str());
            let group = SharedString::from(format!("ug-{}", item.key));
            let (key, weak, text2) = (item.key.clone(), rc.weak.clone(), text.clone());
            // Front matter (often from automated messages) stays out of the
            // bubble; a toggle beside Copy shows it as YAML.
            // The toggle is a developer tool (desktop `SessionTurn`).
            let front = crate::util::split_front_matter(text)
                .and_then(|(front, _)| rc.developer.then_some(front));
            let hover_fg = p.text;
            let fm_key = front_matter_key(&item.key);
            let fm_open = front.is_some() && rc.expanded.contains(&fm_key);
            // The same text find searches (`find::views_of`): for a command,
            // the arguments; `/name` is drawn apart.
            let text = match command {
                Some(command) => command.arguments.clone(),
                None => find::user_body(text).to_string(),
            };
            let expansion_key = expansion_key(&item.key);
            let expansion_open = command.is_some() && rc.expanded.contains(&expansion_key);
            let has_body = command.is_some() || !text.is_empty();
            v_flex()
                .group(group.clone())
                .w_full()
                .items_end()
                .pt_2()
                .gap_1p5()
                .when(!attachments.is_empty(), |el| {
                    el.child(
                        h_flex()
                            .max_w(relative(0.86))
                            .flex_wrap()
                            .justify_end()
                            .gap_1p5()
                            .when(*local, |el| el.opacity(0.7))
                            .children(
                                attachments
                                    .iter()
                                    .enumerate()
                                    .map(|(ix, a)| render_user_attachment(&item.key, ix, a, rc)),
                            ),
                    )
                })
                // Metadata reads before the message it describes. One column
                // holds both and stretches them to the wider one, so the
                // panel and the bubble share their width.
                .when(has_body || attachments.is_empty() || fm_open, |el| {
                    el.child(
                        v_flex()
                            .max_w(relative(0.86))
                            .min_w_0()
                            .items_stretch()
                            .gap_1p5()
                            .when_some(front.clone().filter(|_| fm_open), |el, front| {
                                el.child(render_front_matter(&item.key, &front, rc))
                            })
                            .when(has_body || attachments.is_empty(), |el| {
                                el.child(
                                    // Right-aligned and tinted with the
                                    // accent; the HUD's is a full pill.
                                    prose(
                                        div()
                                            .min_w_0()
                                            .px_3p5()
                                            .py(px(if rc.density.is_compact() { 6. } else { 8. }))
                                            .rounded(px(rc.density.bubble_radius()))
                                            .bg(p.accent_dim),
                                        rc.density,
                                    )
                                    .when(*local, |el| el.opacity(0.7))
                                    .when(!has_body, |el| {
                                        el.text_color(p.dim).child("No message body")
                                    })
                                    // A prompt command: `/name` in the
                                    // mono face, then what followed it.
                                    .when_some(command.as_ref(), |el, command| {
                                        el.child(
                                            h_flex()
                                                .min_w_0()
                                                .items_start()
                                                .gap_x_1p5()
                                                .child(
                                                    div()
                                                        .debug_selector(|| {
                                                            "user-command-name".into()
                                                        })
                                                        .flex_none()
                                                        .font_family(rc.mono.clone())
                                                        .child(format!("/{}", command.name)),
                                                )
                                                .when(!text.is_empty(), |el| {
                                                    el.child(
                                                        div().min_w_0().flex_1().child(
                                                            rc.md
                                                                .markdown(
                                                                    find::user_view_id(&item.key),
                                                                    text.clone(),
                                                                    p,
                                                                )
                                                                .session_references(
                                                                    rc.references.clone(),
                                                                ),
                                                        ),
                                                    )
                                                }),
                                        )
                                    })
                                    // Markdown like the desktop app's user messages.
                                    .when(
                                        command.is_none() && !text.is_empty(),
                                        |el| {
                                            el.min_w_0().child(
                                                rc.md
                                                    .markdown(
                                                        find::user_view_id(&item.key),
                                                        text.clone(),
                                                        p,
                                                    )
                                                    .session_references(rc.references.clone()),
                                            )
                                        },
                                    ),
                                )
                            })
                            // What the model received, on demand.
                            .when_some(
                                command.as_ref().filter(|_| expansion_open),
                                |el, command| {
                                    el.child(render_expansion(&item.key, &command.expansion, rc))
                                },
                            ),
                    )
                })
                .child(
                    h_flex()
                        .h(px(26.))
                        .pr_1()
                        .gap_0p5()
                        .invisible()
                        .group_hover(group, |s| s.visible())
                        .when(copied || fm_open || expansion_open, |el| el.visible())
                        .when(command.is_some(), |el| {
                            let (weak, key) = (rc.weak.clone(), expansion_key.clone());
                            el.child(
                                h_flex()
                                    .id(SharedString::from(format!("uexp-{}", item.key)))
                                    .debug_selector(|| "user-command-toggle".into())
                                    .gap_0p5()
                                    .px_1()
                                    .rounded(px(4.))
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(p.dim)
                                    .hover(move |s| s.text_color(hover_fg))
                                    .child(if expansion_open {
                                        "Hide prompt"
                                    } else {
                                        "Show prompt"
                                    })
                                    .on_click(move |_, _, cx| {
                                        toggle_expanded(&weak, key.clone(), cx)
                                    }),
                            )
                        })
                        .when(front.is_some(), |el| {
                            let (weak, fm_key) = (rc.weak.clone(), fm_key.clone());
                            let label = if fm_open {
                                "Hide metadata"
                            } else {
                                "Show metadata"
                            };
                            el.child(
                                kit::icon_button(
                                    SharedString::from(format!("ufm-{}", item.key)),
                                    IconName::Braces,
                                    label,
                                )
                                .xsmall()
                                .selected(fm_open)
                                .on_click(move |_, _, cx| {
                                    toggle_expanded(&weak, fm_key.clone(), cx)
                                }),
                            )
                        })
                        .child(
                            kit::icon_button(
                                SharedString::from(format!("ucopy-{}", item.key)),
                                if copied {
                                    IconName::Check
                                } else {
                                    IconName::Copy
                                },
                                if copied { "Copied" } else { "Copy prompt" },
                            )
                            .xsmall()
                            .debug_selector(|| "user-copy".into())
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text2.clone()));
                                let key = key.clone();
                                let _ = weak.update(cx, |this, cx| this.flash_copied(key, cx));
                            }),
                        ),
                )
                .into_any_element()
        }
        ItemKind::Agent { text } => agent_message(ix, item, text, actions, rc).into_any_element(),
        ItemKind::Work(entries) => v_flex()
            .w_full()
            .when(rc.density.hover_actions(), |el| el.group(turn_group(ix)))
            .child(render_work(ix, item, entries, rc))
            .when_some(actions, |el, stats| {
                el.child(turn_actions(ix, item, stats, rc))
            })
            .into_any_element(),
        // A limit or refusal that needs words, not a red line: a soft card.
        ItemKind::Notice { text, detail, .. } if !detail.is_empty() => h_flex()
            .w_full()
            .items_start()
            .gap_3()
            .px_4()
            .py_3()
            .rounded(px(12.))
            .bg(p.warn.opacity(0.08))
            .border_1()
            .border_color(p.warn.opacity(0.25))
            .child(
                div()
                    .pt(px(1.))
                    .child(kit::icon(IconName::Gauge, 16., p.warn)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().text_sm().font_semibold().child(text.clone()))
                    .children(detail.iter().map(|line| {
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .whitespace_normal()
                            .child(line.clone())
                    })),
            )
            .into_any_element(),
        ItemKind::Notice { text, error, .. } => h_flex()
            .w_full()
            .justify_center()
            .gap_1p5()
            .py_1()
            .text_xs()
            .text_color(if *error { p.danger } else { p.dim })
            .when(*error, |el| {
                el.child(kit::icon(IconName::CircleAlert, 12., p.danger))
            })
            .child(text.clone())
            .into_any_element(),
        ItemKind::Compaction(c) => render_compaction(item, c, rc),
        ItemKind::Failure {
            client_prompt_id,
            failure,
        } => render_failure(item, client_prompt_id, failure, rc),
        ItemKind::Command {
            name,
            arguments,
            output,
            state,
            reply,
        } => render_command(item, name, arguments, output, *state, reply.as_deref(), rc),
    };
    row_frame(ix, body, (true, true), rc)
}

/// Type of the conversation: the HUD reads in the system UI font at 14.5 px
/// (design D15); the main window keeps the theme's font at its small size.
fn prose<E: Styled>(el: E, density: Density) -> E {
    if density.is_compact() {
        el.text_size(px(COMPACT_PROSE_PX))
            .font_family(kit::SYSTEM_UI)
    } else {
        el.text_sm()
    }
}

/// An assistant reply: text straight on the surface behind the transcript, in
/// both densities, with no card, border or fill of its own. The turn's actions
/// (copy, undo, fork) follow it.
fn agent_message(
    ix: usize,
    item: &Item,
    text: &str,
    actions: Option<(usize, usize, usize)>,
    rc: &RenderCtx,
) -> Div {
    prose(v_flex().w_full().px_1(), rc.density)
        .when(rc.density.hover_actions(), |el| el.group(turn_group(ix)))
        .child(
            rc.md
                .markdown(find::reply_view_id(&item.key), text.to_owned(), &rc.p)
                .session_references(if rc.running && ix == rc.last_ix {
                    None
                } else {
                    rc.references.clone()
                })
                .motion(md::stream_motion(rc.stream_fade)),
        )
        .when_some(actions, |el, stats| {
            el.child(turn_actions(ix, item, stats, rc))
        })
}

/// The document column around a row. `(top, bottom)`: the row starts or
/// ends its item, so it takes the gap between items on that side (rows of a
/// split work group sit flush against each other).
fn row_frame(
    ix: usize,
    body: AnyElement,
    (top, bottom): (bool, bool),
    rc: &RenderCtx,
) -> AnyElement {
    // Turns rolled back by an undo stay visible, dimmed, until the next prompt.
    let reverted = rc.reverted_from.is_some_and(|r| ix >= r);
    // Center the column like a document; the list itself spans the page.
    div()
        .w_full()
        .flex()
        .justify_center()
        .px(px(rc.density.row_pad()))
        .when(top, |el| el.pt_1())
        .when(bottom, |el| el.pb_1())
        .when(reverted, |el| el.opacity(0.5))
        .child(
            div()
                .w_full()
                .max_w(px(rc.density.column_max()))
                .child(body),
        )
        .into_any_element()
}

/// One transcript list row: a whole view item, or part of a large work
/// group (see [`SPLIT_BLOCKS`]).
#[derive(Clone)]
struct Row {
    item: Rc<Item>,
    /// Index of the item in the view.
    ix: usize,
    part: Part,
    key: String,
}

#[derive(Clone, Debug, PartialEq)]
enum Part {
    Whole,
    /// The group's header row.
    Head,
    /// One visible block: `entries[range]`.
    Block {
        range: Range<usize>,
        live: bool,
        /// First row of the group (no header) / last row of the group.
        first: bool,
        last: bool,
    },
}

/// A row before its item is snapshotted: view index, part and key.
struct RowSpec {
    ix: usize,
    part: Part,
    key: String,
}

/// Rows of the view: one per item, and a large expanded work group as its
/// header plus one row per visible block.
fn transcript_rows(view: &[Item], rc: &RenderCtx) -> Vec<RowSpec> {
    let mut rows = Vec::with_capacity(view.len());
    for (ix, item) in view.iter().enumerate() {
        let plan = match &item.kind {
            ItemKind::Work(entries) => Some(WorkPlan::of(ix, item, entries, rc)),
            _ => None,
        };
        let (Some(plan), ItemKind::Work(entries)) = (plan.filter(WorkPlan::split), &item.kind)
        else {
            rows.push(RowSpec {
                key: item.key.clone(),
                ix,
                part: Part::Whole,
            });
            continue;
        };
        if plan.has_header() {
            rows.push(RowSpec {
                key: format!("{}#head", item.key),
                ix,
                part: Part::Head,
            });
        }
        let visible = plan.visible();
        let n = visible.len();
        for (i, block) in visible.iter().enumerate() {
            rows.push(RowSpec {
                key: format!("{}#{}", item.key, entries[block.start].id()),
                ix,
                part: Part::Block {
                    range: block.clone(),
                    live: plan.live_tail && i + 1 == n,
                    first: i == 0 && !plan.has_header(),
                    last: i + 1 == n,
                },
            });
        }
    }
    rows
}

fn render_row(row: &Row, rc: &RenderCtx) -> AnyElement {
    let (ix, item) = (row.ix, row.item.as_ref());
    match (&row.part, &item.kind) {
        (Part::Head, ItemKind::Work(entries)) => {
            let plan = WorkPlan::of(ix, item, entries, rc);
            let body =
                work_header(item, entries, &plan, rc).unwrap_or_else(|| div().into_any_element());
            row_frame(ix, body, (true, false), rc)
        }
        (
            Part::Block {
                range,
                live,
                first,
                last,
            },
            ItemKind::Work(entries),
        ) => {
            let actions = last.then(|| turn_actions_of(ix, rc)).flatten();
            let body = v_flex()
                .w_full()
                .when(rc.density.hover_actions(), |el| el.group(turn_group(ix)))
                .child(render_block(&entries[range.clone()], *live, rc))
                .when_some(actions, |el, stats| {
                    el.child(turn_actions(ix, item, stats, rc))
                })
                .into_any_element();
            row_frame(ix, body, (*first, *last), rc)
        }
        _ => render_item(ix, item, rc),
    }
}

/// Response actions of a turn's closing item. The running turn gets only
/// its change pill, once it changed something (desktop: the pill is there
/// while the turn works; copy, undo and fork wait until it settles).
fn turn_actions_of(ix: usize, rc: &RenderCtx) -> Option<(usize, usize, usize)> {
    rc.turn_end
        .get(&ix)
        .copied()
        .filter(|&(adds, dels, _)| !rc.live_turn(ix) || adds > 0 || dels > 0)
}

/// A slash command the agent runs itself: a record of an action, not a
/// message. A command icon, `/name` and its arguments in the code face, the
/// state at the end; no fill, a 1 px outline. The reply text follows in the
/// tool-output block.
fn render_command(
    item: &Item,
    name: &str,
    arguments: &str,
    output: &str,
    state: CommandState,
    reply: Option<&WorktreeReply>,
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    let key = item.key.clone();
    let typed = if arguments.is_empty() {
        format!("/{name}")
    } else {
        format!("/{name} {arguments}")
    };
    let group = SharedString::from(format!("cmdg-{key}"));
    let copied = rc.copied.as_deref() == Some(item.key.as_str());
    let tip = typed.clone();
    let header = h_flex()
        .id(SharedString::from(format!("cmd-{key}")))
        .debug_selector(|| "command-row".into())
        .w_full()
        .gap_2()
        .px_1p5()
        .min_h(px(26.))
        .items_center()
        .rounded(rc.radius)
        .border_1()
        .border_color(p.border)
        .text_xs()
        .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
        .child(
            div()
                .debug_selector(|| "command-icon".into())
                .flex_none()
                .child(kit::icon(IconName::SquareSlash, 14., p.muted)),
        )
        .child(
            h_flex()
                .min_w_0()
                .flex_1()
                .gap_x_1p5()
                .overflow_hidden()
                .font_family(rc.mono.clone())
                .text_size(kit::mono_px_at(rc.mono_scale, 12.))
                .child(
                    div()
                        .debug_selector(|| "command-name".into())
                        .flex_none()
                        .text_color(p.text)
                        .child(format!("/{name}")),
                )
                .when(!arguments.is_empty(), |el| {
                    el.child(
                        div()
                            .debug_selector(|| "command-arguments".into())
                            .min_w_0()
                            .truncate()
                            .text_color(p.muted)
                            .child(arguments.replace('\n', " ")),
                    )
                }),
        )
        .child(match state {
            CommandState::Running => div()
                .debug_selector(|| "command-running".into())
                .flex_none()
                .child(kit::spinner(
                    SharedString::from(format!("cmdspin-{key}")),
                    13.,
                    p.accent,
                ))
                .into_any_element(),
            CommandState::Done => div().into_any_element(),
            CommandState::Failed => div()
                .debug_selector(|| "command-failed".into())
                .flex_none()
                .child(kit::icon(IconName::CircleAlert, 13., p.danger))
                .into_any_element(),
        });
    let has_output = !output.trim().is_empty();
    let cap = rc.density.output_lines();
    let shown = output.to_owned();
    let (text, more) = clipped_with_more(&item.key, output, cap, rc);
    let (weak, copy_key) = (rc.weak.clone(), item.key.clone());
    v_flex()
        .group(group.clone())
        .w_full()
        .gap_1()
        .child(header)
        .when(has_output, |el| {
            el.child(match reply {
                // A reply with a card (design D8): the card, not its text.
                Some(reply) => super::selectable::block(
                    SharedString::from(format!("sel-{}", item.key)),
                    tool_cards::reply_card(&item.key, reply, output, rc),
                )
                .into_any_element(),
                None => v_flex()
                    .w_full()
                    .child(
                        code_block(text, p, &rc.mono, rc.mono_scale)
                            .debug_selector(|| "command-output".into())
                            .text_color(if state == CommandState::Failed {
                                p.danger
                            } else {
                                p.muted
                            }),
                    )
                    .children(
                        more.map(|more| div().debug_selector(|| "command-more".into()).child(more)),
                    )
                    .into_any_element(),
            })
            .child(
                h_flex()
                    .h(px(26.))
                    .pr_1()
                    .invisible()
                    .group_hover(group, |s| s.visible())
                    .when(copied, |el| el.visible())
                    .child(
                        kit::icon_button(
                            SharedString::from(format!("cmdcopy-{key}")),
                            if copied {
                                IconName::Check
                            } else {
                                IconName::Copy
                            },
                            if copied { "Copied" } else { "Copy output" },
                        )
                        .xsmall()
                        .debug_selector(|| "command-copy".into())
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(shown.clone()));
                            let key = copy_key.clone();
                            let _ = weak.update(cx, |this, cx| this.flash_copied(key, cx));
                        }),
                    ),
            )
        })
        .into_any_element()
}

/// Context-compaction divider (desktop `SessionCompactionDivider`): a rule
/// with status, token counts and an expandable summary.
fn render_compaction(item: &Item, c: &Compaction, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let running = c.status == CompactionStatus::InProgress;
    let (tone, mark): (Hsla, AnyElement) = match c.status {
        CompactionStatus::InProgress => (
            p.muted,
            kit::spinner(SharedString::from(format!("cspin-{}", c.id)), 13., p.accent)
                .into_any_element(),
        ),
        CompactionStatus::Failed => (
            p.danger,
            kit::icon(IconName::TriangleAlert, 13., p.danger).into_any_element(),
        ),
        CompactionStatus::Cancelled => (
            p.dim,
            kit::icon(IconName::FoldVertical, 13., p.dim).into_any_element(),
        ),
        CompactionStatus::Completed => (
            p.muted,
            kit::icon(IconName::FoldVertical, 13., p.muted).into_any_element(),
        ),
    };
    let has_summary = !c.summary.trim().is_empty();
    // The instructions of a manual `/compact`, shown in full in the details.
    let instructions = c
        .requested
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let has_details = has_summary || instructions.is_some();
    let open = has_details && rc.expanded.contains(&item.key);
    let rule = || div().flex_1().h(px(1.)).bg(p.border);
    let (hover_fg, weak, key) = (p.text, rc.weak.clone(), item.key.clone());
    let header = h_flex()
        .w_full()
        .gap_2()
        .child(rule())
        .child(
            h_flex()
                .flex_none()
                .max_w(relative(0.8))
                .gap_1p5()
                .text_xs()
                .child(mark)
                .child(
                    div()
                        .font_semibold()
                        .text_color(if running { p.text } else { tone })
                        .child(c.title()),
                )
                .children(c.detail().map(|d| {
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(if c.status == CompactionStatus::Failed {
                            p.danger
                        } else {
                            p.dim
                        })
                        .child(d)
                }))
                // A manual compaction names its command; the instructions
                // follow on one truncated line.
                .when(c.requested.is_some(), |el| {
                    el.child(
                        div()
                            .id(SharedString::from(format!("creq-{}", item.key)))
                            .debug_selector(|| "compaction-command".into())
                            .flex_none()
                            .font_family(rc.mono.clone())
                            .text_color(p.muted)
                            .child("/compact"),
                    )
                    .when_some(instructions, |el, text| {
                        el.child(
                            div()
                                .debug_selector(|| "compaction-request".into())
                                .min_w_0()
                                .truncate()
                                .text_color(p.dim)
                                .child(text.replace('\n', " ")),
                        )
                    })
                })
                .when(has_details, |el| {
                    el.child(
                        h_flex()
                            .id(SharedString::from(format!("ctoggle-{}", item.key)))
                            .gap_0p5()
                            .px_1()
                            .rounded(px(4.))
                            .cursor_pointer()
                            .text_color(p.dim)
                            .hover(move |s| s.text_color(hover_fg))
                            .child(match (open, has_summary) {
                                (true, true) => "Hide summary",
                                (false, true) => "Show summary",
                                (true, false) => "Hide details",
                                (false, false) => "Show details",
                            })
                            .child(kit::icon(
                                if open {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                },
                                12.,
                                p.dim,
                            ))
                            .on_click(move |_, _, cx| toggle_expanded(&weak, key.clone(), cx)),
                    )
                }),
        )
        .child(rule());
    // Streaming summaries stay plain text until settled, like live replies.
    let summary = open.then(|| {
        let body = if running {
            div()
                .text_sm()
                .text_color(p.muted)
                .child(c.summary.clone())
                .into_any_element()
        } else {
            div()
                .text_sm()
                .child(
                    rc.md
                        .markdown(format!("cmd-{}", item.key), c.summary.clone(), p),
                )
                .into_any_element()
        };
        div()
            .mt_2()
            .px_4()
            .py_3()
            .rounded(px(10.))
            .bg(p.card)
            .when_some(instructions, |el, text| {
                el.child(
                    v_flex()
                        .id(SharedString::from(format!("cinstr-{}", item.key)))
                        .debug_selector(|| "compaction-instructions".into())
                        .gap_0p5()
                        .when(has_summary, |el| {
                            el.pb_2().mb_2().border_b_1().border_color(p.border)
                        })
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(p.dim)
                                .child("Instructions"),
                        )
                        .child(div().text_sm().text_color(p.muted).child(text.to_owned())),
                )
            })
            .when(has_summary, |el| el.child(body))
    });
    v_flex()
        .w_full()
        .py_1()
        .child(header)
        .children(summary)
        .into_any_element()
}

/// What the agent is doing right now, for the activity bar.
fn activity(view: &SessionView) -> (String, Option<String>) {
    // The runtime only knows the turn is busy; the compaction knows why.
    if view.active_compaction().is_some() {
        return (COMPACTING_LABEL.into(), None);
    }
    match view.items.last().map(|i| &i.kind) {
        Some(ItemKind::Work(entries)) => match entries.last() {
            Some(WorkEntry::Tool(call)) if call.running() => {
                let more = entries
                    .iter()
                    .filter(|e| matches!(e, WorkEntry::Tool(c) if c.running()))
                    .count();
                let preview = compact(&tool_preview(call, &view.cwd));
                let title = if more > 1 {
                    format!("{} (+{} active)", tool_label(call), more - 1)
                } else {
                    tool_label(call)
                };
                (title, (!preview.is_empty()).then_some(preview))
            }
            Some(WorkEntry::Thought(_)) => ("Thinking…".into(), None),
            _ => ("Working…".into(), None),
        },
        Some(ItemKind::Agent { .. }) => ("Responding…".into(), None),
        Some(ItemKind::User { local: true, .. }) => ("Sending prompt…".into(), None),
        Some(ItemKind::Command {
            name,
            state: CommandState::Running,
            ..
        }) => (format!("Running /{name}…"), None),
        _ => ("Working…".into(), None),
    }
}

fn segmented(
    id: &'static str,
    option: &SelectOption,
    pending: bool,
    p: &Palette,
    cx: &mut Context<SessionPane>,
) -> Div {
    let config_id = option.id.clone();
    kit::segment_bar(p).children(
        option
            .choices
            .iter()
            .enumerate()
            .map(|(ix, (value, label))| {
                let (config_id, value) = (config_id.clone(), value.clone());
                kit::segment((id, ix), option.current == value, p)
                    .flex_1()
                    .label(label.clone())
                    .inactive(pending)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_option(&config_id, &value, cx);
                        this.restore_focus(window, cx);
                    }))
            }),
    )
}

/// One usage column: segmented donut with the total (or the selected
/// category's exact count) in the centre, a caption, and a clickable color key.
fn usage_ring(
    chart: &usage::Chart,
    selected: Option<TokenKey>,
    pinned: Option<TokenKey>,
    p: &Palette,
    cx: &mut Context<SessionPane>,
) -> Div {
    const SIZE: f32 = 76.;
    let active = selected.and_then(|k| chart.segment(k));
    let segments: Vec<(f32, Hsla)> = chart
        .segments
        .iter()
        .map(|s| {
            let color: Hsla = rgb(s.key.color(p.dark)).into();
            let dimmed = active.is_some_and(|a| a.key != s.key);
            (s.share, if dimmed { color.opacity(0.25) } else { color })
        })
        .collect();
    let (value, exact) = match active {
        Some(a) => (
            a.count
                .map_or("Not reported".to_string(), usage::format_exact),
            true,
        ),
        None => (usage::format_tokens(chart.total), false),
    };
    let label = match active {
        Some(a) => a.key.short().to_string(),
        None if chart.complete => chart.label.to_string(),
        None => format!("Reported {}", chart.label.to_lowercase()),
    };
    let caption = match active {
        Some(a) if a.count.is_none() => "Count unavailable".to_string(),
        Some(a) if chart.complete && chart.total > 0 => {
            format!("{:.1}% of {}", a.share * 100., chart.label.to_lowercase())
        }
        Some(_) => "Reported count".to_string(),
        None => chart.takeaway.clone(),
    };
    let key = h_flex()
        .flex_wrap()
        .justify_center()
        .gap_0p5()
        .children(chart.segments.iter().map(|s| {
            let k = s.key;
            let on = pinned == Some(k);
            let hover = p.card_hover;
            let hint = k.hint();
            let color: Hsla = rgb(k.color(p.dark)).into();
            h_flex()
                .id(SharedString::from(format!("usage-key-{}", k.short())))
                .gap_1()
                .px_1()
                .py_0p5()
                .rounded(px(6.))
                .cursor_pointer()
                .text_xs()
                .text_color(if on { p.text } else { p.muted })
                .when(on, |el| el.bg(hover))
                .hover(move |s| s.bg(hover))
                .child(div().size(px(7.)).rounded_full().bg(color))
                .child(k.short())
                .tooltip(move |window, cx| kit::wrap_tip(hint).build(window, cx))
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    this.usage_hovered = hovered
                        .then_some(k)
                        .or(this.usage_hovered.filter(|h| *h != k));
                    cx.notify();
                }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.usage_pinned == Some(k) {
                        this.usage_pinned = None;
                        this.usage_hovered = None;
                    } else {
                        this.usage_pinned = Some(k);
                    }
                    cx.notify();
                }))
        }));
    v_flex()
        .min_w_0()
        .items_center()
        .gap_1()
        .px_1()
        .child(
            div()
                .relative()
                .size(px(SIZE))
                .child(kit::donut(
                    segments,
                    SIZE,
                    8.,
                    p.card_hover,
                    !chart.complete,
                ))
                .child(
                    v_flex()
                        .absolute()
                        .inset_0()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .font_medium()
                                .text_color(p.text)
                                .when(exact, |el| el.text_size(kit::rpx(11.)))
                                .when(!exact, |el| el.text_size(kit::rpx(16.)))
                                .child(value),
                        )
                        .child(
                            div()
                                .text_size(kit::rpx(11.))
                                .text_color(p.muted)
                                .child(label),
                        ),
                ),
        )
        .child(
            div()
                .h(kit::rpx(16.))
                .text_size(kit::rpx(11.))
                .font_family(kit::mono_family(cx))
                .text_color(p.dim)
                .truncate()
                .child(caption),
        )
        .child(key)
}

/// Strength of the composer's outline in the mode's tone. A starting value,
/// tuned by hand over a bright and a dark window (design D20).
const MODE_OUTLINE_STRENGTH: f32 = 0.45;

/// What a conversation runs with, as the quick panel's header shows it
/// (design D20).
#[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
pub(crate) struct RunLabels {
    /// The model's name.
    pub model: String,
    /// A model change is in flight.
    pub model_pending: bool,
    /// The agent lists models to choose from.
    pub can_pick_model: bool,
    /// The reasoning effort's name; `None` when the agent offers none.
    pub effort: Option<String>,
    /// The names of every effort the agent offers, so the effort's box can
    /// be as wide as the widest and changing it moves nothing.
    pub efforts: Vec<String>,
    /// An effort change is in flight.
    pub effort_pending: bool,
}

impl SessionPane {
    /// Tokens used and the context size of the session shown, as the usage
    /// ring draws them: what the agent reports, else the last request's
    /// tokens against the model list's size. `None` when the size is unknown.
    pub(crate) fn context_usage(&self, cx: &App) -> Option<(u64, u64)> {
        let session = self.view(cx)?;
        let model_context = self
            .store
            .read(cx)
            .session_model(session)
            .and_then(|m| m.context)
            .filter(|size| *size > 0);
        session
            .usage
            .or_else(|| session.last_used.zip(model_context))
            .filter(|(_, size)| *size > 0)
    }

    /// Tab / Shift+Tab in the session composer: next / previous agent mode.
    pub(super) fn cycle_session_mode(&mut self, back: bool, cx: &mut Context<Self>) {
        let Some(option) = self.view(cx).and_then(|v| {
            let key = |o: &SelectOption| {
                if o.id.is_empty() {
                    "mode".to_string()
                } else {
                    o.id.clone()
                }
            };
            v.mode_option()
                .filter(|o| !o.choices.is_empty() && !v.pending_options.contains(&key(o)))
        }) else {
            return;
        };
        let n = option.choices.len();
        let at = option
            .choices
            .iter()
            .position(|(v, _)| *v == option.current)
            .unwrap_or(0);
        let next = if back { (at + n - 1) % n } else { (at + 1) % n };
        let value = option.choices[next].0.clone();
        self.set_option(&option.id, &value, cx);
    }

    /// Whether the shown session can take `command` (or, with `None`, an
    /// ordinary prompt) now, and if not, why (slash-command-actions D3): its
    /// agent is connected, it has loaded without error, and a running turn
    /// can be steered or queued (a command must also accept queueing).
    /// Typed prompts and palette commands share this check; the first
    /// failing check wins.
    pub(crate) fn readiness(
        &self,
        command: Option<&SlashCommandView>,
        cx: &App,
    ) -> Result<(), Blocked> {
        let Some(session) = self.session.as_ref() else {
            return Err(Blocked::NotConnected);
        };
        let open = session.read(cx);
        let view = &open.view;
        // Without a connection the prompt would be dropped: keep it in the
        // composer until the agent is back.
        let connected = self
            .store
            .read(cx)
            .runtime(&view.agent_id)
            .is_some_and(|rt| rt.is_connected());
        if !connected {
            return Err(Blocked::NotConnected);
        }
        // A read-only session (archived, handed off) takes no prompts.
        if view.access.is_some() {
            return Err(Blocked::ReadOnly);
        }
        if view.loading {
            return Err(Blocked::Loading);
        }
        if view.error.is_some() {
            return Err(Blocked::LoadFailed);
        }
        if view.running() {
            let queues = command.is_none_or(|c| CommandTraits::of(c).accepts_queue);
            if !open.can_control_run() || !queues {
                return Err(Blocked::TurnRunning);
            }
        }
        Ok(())
    }

    pub(crate) fn send_session_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.prompt.read(cx).value().trim().to_string();
        if text.is_empty() && self.attachments.is_empty() {
            return;
        }
        let command = recognise(&text, self.slash_commands(cx)).cloned();
        if let Err(blocked) = self.readiness(command.as_ref(), cx) {
            // A blocked command keeps its text and says why under the
            // composer; an ordinary prompt stays silent, as before.
            self.blocked = command.map(|_| blocked);
            cx.notify();
            return;
        }
        self.blocked = None;
        let Some(session) = self.session.clone() else {
            return;
        };
        let attachments = std::mem::take(&mut self.attachments);
        self.attach_error = None;
        let delivery = self.delivery;
        self.store.update(cx, |s, cx| {
            s.send_prompt(&session, text, attachments, delivery, cx)
        });
        self.prompt
            .update(cx, |s, cx| s.set_value(SharedString::default(), window, cx));
        self.transcript.list.set_follow_mode(FollowMode::Tail);
        self.transcript.list.scroll_to_end();
    }

    pub(super) fn flash_copied(&mut self, key: String, cx: &mut Context<Self>) {
        self.copied = Some(key.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1200))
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

    /// Ask before rolling the workspace back to `message_id` (desktop
    /// "Undo workspace changes?" dialog).
    pub(super) fn request_undo(&mut self, message_id: String, cx: &mut Context<Self>) {
        let ok = self.session.as_ref().is_some_and(|session| {
            let open = session.read(cx);
            let v = &open.view;
            open.supports_undo()
                && !v.running()
                && !v.undo_pending
                && v.undo_affected_turns(&message_id).is_some()
        });
        if ok {
            cx.emit(SessionPaneEvent::ConfirmUndo(message_id));
        }
    }

    fn copy_turn(&mut self, ix: usize, key: String, cx: &mut Context<Self>) {
        let text = self.view(cx).map(|v| v.turn_text(ix)).unwrap_or_default();
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.flash_copied(key, cx);
    }

    fn scroll_to_latest(&mut self, cx: &mut Context<Self>) {
        self.transcript.list.set_follow_mode(FollowMode::Tail);
        self.transcript.list.scroll_to_end();
        cx.notify();
    }

    /// Above the composer: the owner of a remote session did not answer on
    /// open, so the transcript is the last saved copy. The composer stays
    /// usable (the agent connects on demand); `Reconnect` attaches now.
    pub(super) fn reconnect_notice(
        &self,
        view: &SessionView,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let link = view.remote_link.as_ref()?;
        link.detached.as_ref()?;
        let node = link.node_name().to_owned();
        let text = detached_notice_text(link)?;
        let session = self.session.as_ref()?.read(cx);
        let (can_reconnect, busy) = (session.can_reconnect(), session.reconnecting());
        Some(
            h_flex()
                .id("session-detached")
                .debug_selector(|| "session-detached".into())
                .w_full()
                .gap_2()
                .px_4()
                .py_2()
                .rounded(px(14.))
                .bg(p.surface)
                .border_1()
                .border_color(p.border)
                .text_sm()
                .text_color(p.muted)
                .items_center()
                .child(kit::icon(IconName::WifiOff, 14., p.muted))
                .child(div().flex_1().min_w_0().child(text))
                .when(can_reconnect, |row| {
                    row.child(
                        kit::button("session-reconnect")
                            .ghost()
                            .small()
                            .label("Reconnect")
                            .accessibility_label(format!("Reconnect to {node}"))
                            .loading(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.reconnect(cx))),
                    )
                })
                .into_any_element(),
        )
    }

    /// `Reconnect`: attach the detached remote session now.
    pub(super) fn reconnect(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session.update(cx, |open, cx| open.reconnect(ReconnectOrigin::Manual, cx));
        }
    }

    /// Above the composer: MCP servers this session left out, with sign-in
    /// (desktop `session-mcp-auth-notice`). Hidden for read-only sessions.
    pub(super) fn mcp_notice(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (agent, cwd, oauth, skipped, skey) = {
            let store = self.store.read(cx);
            let view = self.view(cx).filter(|v| v.access.is_none())?;
            let (agent, cwd) = (view.agent_id.clone(), view.cwd.clone());
            let skey = SessionKey::new(&view.agent_id, &view.session_id);
            // A server of the composer's MCP row says its own state there,
            // unless signing in can help: the chips have no sign-in, so that
            // notice stays.
            let chips = store.mcp_chips(&skey);
            let chipped: Vec<&str> = chips.iter().map(|c| c.name.as_str()).collect();
            // Servers this app attached (a connector, D13): after signing in,
            // sending the list again brings them in; no new session needed.
            let ours: Vec<&str> = chips
                .iter()
                .filter(|c| c.id.is_some())
                .map(|c| c.name.as_str())
                .collect();
            let skipped: Vec<_> = store
                .skipped_mcp(&skey)
                .into_iter()
                .filter(|s| s.offers_sign_in() || !chipped.contains(&s.server.as_str()))
                .map(|s| {
                    let signed_in = store.mcp_signed_in(&agent, &s.provider);
                    let busy = store.is_pending(&agent, &format!("oauth:{}", s.provider));
                    let attached = ours.contains(&s.server.as_str());
                    (s, signed_in, busy, attached)
                })
                .collect();
            let oauth = store
                .runtime(&agent)
                .and_then(|rt| rt.auth_state.oauth.clone());
            (agent, cwd, oauth, skipped, skey)
        };
        if skipped.is_empty() {
            return None;
        }
        let rows: Vec<AnyElement> = skipped
            .iter()
            .map(|(server, signed_in, busy, attached)| {
                let (signed_in, busy, attached) = (*signed_in, *busy, *attached);
                let key: SharedString = server.server.clone().into();
                let signing = oauth.as_ref().filter(|f| f.provider == server.provider);
                let text = if signed_in && attached {
                    format!("Signed in to \"{}\".", server.server)
                } else if signed_in {
                    format!(
                        "Signed in to \"{}\". Start a new session to use its tools.",
                        server.server
                    )
                } else {
                    server.describe()
                };
                let tone = if server.error.is_some() {
                    p.warn
                } else {
                    p.accent
                };
                let actions = h_flex()
                    .flex_none()
                    .gap_1p5()
                    .when(signed_in && attached, |el| {
                        let skey = skey.clone();
                        let selector = format!("mcp-notice-use-{}", server.server);
                        el.child(
                            accent_btn(kit::keyed("mcp-notice-use", key.clone()), true, true, p)
                                .debug_selector(move || selector)
                                .child("Use in this session")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let store = this.store.clone();
                                    let selection = store.read(cx).mcp_selection(&skey);
                                    super::mcp_servers::request_selection(
                                        store,
                                        skey.clone(),
                                        selection,
                                        true,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(signed_in && !attached, |el| {
                        let (agent, cwd) = (agent.clone(), cwd.clone());
                        el.child(
                            accent_btn(kit::keyed("mcp-notice-new", key.clone()), true, true, p)
                                .child("New session")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(SessionPaneEvent::NewSessionIn {
                                        cwd: cwd.clone(),
                                        agent: agent.clone(),
                                    })
                                })),
                        )
                    })
                    .when(!signed_in && server.offers_sign_in(), |el| {
                        let enabled = signing.is_none() && oauth.is_none() && !busy;
                        let (agent, provider) = (agent.clone(), server.provider.clone());
                        let selector = format!("mcp-notice-signin-{}", server.server);
                        el.child(
                            flat_btn(
                                kit::keyed("mcp-notice-signin", key.clone()),
                                enabled,
                                true,
                                p,
                            )
                            .debug_selector(move || selector)
                            .child(kit::icon(IconName::LogIn, 14., p.text))
                            .child(if server.error.is_some() {
                                "Retry sign-in"
                            } else {
                                "Sign in"
                            })
                            .when(enabled, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.store
                                        .update(cx, |s, cx| s.start_oauth(&agent, &provider, cx))
                                }))
                            }),
                        )
                        .when(server.error.is_some(), |el| {
                            el.child(
                                flat_btn(
                                    kit::keyed("mcp-notice-settings", key.clone()),
                                    true,
                                    true,
                                    p,
                                )
                                .child("Settings")
                                .on_click(cx.listener(
                                    |_, _, _, cx| cx.emit(SessionPaneEvent::ConnectorSettings),
                                )),
                            )
                        })
                    })
                    .child({
                        let name = server.server.clone();
                        let skey = skey.clone();
                        kit::icon_button(
                            kit::keyed("mcp-notice-dismiss", key.clone()),
                            IconName::X,
                            "Dismiss",
                        )
                        .xsmall()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.store
                                .update(cx, |s, cx| s.dismiss_skipped_mcp(&skey, &name, cx))
                        }))
                    });
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2p5()
                            .child(kit::icon(
                                if signed_in {
                                    IconName::CircleCheck
                                } else {
                                    IconName::Plug
                                },
                                15.,
                                if signed_in { p.success } else { tone },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(p.text)
                                    .child(text),
                            )
                            .child(actions),
                    )
                    .children(signing.map(|flow| {
                        oauth_flow_box(&self.store, &self.oauth_code, &agent, flow, key.clone(), p)
                    }))
                    .into_any_element()
            })
            .collect();
        Some(
            v_flex()
                .id("mcp-notice")
                .debug_selector(|| "mcp-notice".into())
                .w_full()
                .gap_2()
                .px_3()
                .py_2p5()
                .rounded(px(12.))
                .bg(kit::overlay_fill(p))
                .border_1()
                .border_color(p.border)
                .children(rows)
                .into_any_element(),
        )
    }

    /// "Configure · N" of Session options, when the session has delegates.
    pub(super) fn delegate_option_row(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let store = self.store.read(cx);
        let skey = self.key(cx)?;
        if !store.supports_delegate_routing(skey.agent.as_str()) {
            return None;
        }
        let state = store.delegate_state(&skey).cloned().unwrap_or_default();
        if !state.has_routes() {
            return None;
        }
        let count = state.routes.as_ref().map_or(0, |r| r.assignments.len());
        Some(
            h_flex()
                .gap_2()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().font_medium().child("Delegate routing"))
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.muted)
                                .child("Model per delegate."),
                        ),
                )
                .child(
                    kit::flat_btn("open-delegates", !state.loading, true, p)
                        .child(if state.loading {
                            kit::spinner("delegates-row-spin", 13., p.muted).into_any_element()
                        } else {
                            kit::icon(IconName::Waypoints, 14., p.text).into_any_element()
                        })
                        .child(if state.error.is_some() {
                            "Retry".to_string()
                        } else if count > 0 {
                            format!("Configure · {count}")
                        } else {
                            "Configure".to_string()
                        })
                        .when(!state.loading, |el| {
                            el.on_click(
                                cx.listener(|_, _, _, cx| cx.emit(SessionPaneEvent::Delegates)),
                            )
                        }),
                ),
        )
    }

    /// The composer's model pill: the chosen model (with the mesh icon when
    /// another machine serves it), the reasoning badge, and the picker on click.
    fn model_picker_button(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let store = self.store.read(cx);
        let view = self.view(cx);
        let has_models = view.is_some_and(|v| !store.models(&v.agent_id).is_empty());
        let model = view.and_then(|v| store.session_model(v)).cloned();
        let label = model
            .as_ref()
            .map(|m| m.label.clone())
            .or_else(|| view.and_then(|v| v.model_label()))
            .unwrap_or_else(|| {
                if has_models {
                    "Choose model"
                } else {
                    "Model unknown"
                }
                .into()
            });
        let reasoning = view
            .and_then(|v| v.reasoning_option())
            .map(|r| (r.current_label(), r.current))
            .filter(|(label, _)| !label.is_empty());
        // Busy while a model change, or a mode change (whose model follows),
        // is unconfirmed.
        let pending = view
            .is_some_and(|v| v.pending_options.contains("model") || store.mode_change_pending(v));
        let agent = view.map(|v| v.agent_id.to_string());
        let direct_payer = view
            .and_then(|v| store.session_summary(&v.agent_id, &v.session_id))
            .is_some_and(|s| s.remote.is_none());
        let usage =
            super::start::model_usage_dot(store, agent.as_deref(), model.as_ref(), direct_payer, p);
        let tip = model.clone().map(|m| {
            super::start::model_tooltip(self.store.clone(), agent.clone(), m, direct_payer)
        });
        if let Some(v) = view
            && let Some(m) = model.as_ref().filter(|m| m.node_id.is_some())
            && direct_payer
        {
            let (store, agent, model) = (self.store.clone(), v.agent_id.clone(), m.clone());
            cx.defer(move |cx| store.update(cx, |s, cx| s.load_remote_usage(&agent, &[model], cx)));
        }
        let button =
            super::start::model_toolbar_button("s-model", label, model.as_ref(), pending, usage, p)
                .when_some(tip, |el, tip| el.tooltip(tip))
                .when(has_models && !pending, |el| {
                    el.on_click(cx.listener(|_, _, _, cx| cx.emit(SessionPaneEvent::ModelPicker)))
                });
        match reasoning {
            Some((text, level)) => {
                badged_tone(button, &text, super::start::reasoning_color(&level, p), p)
                    .into_any_element()
            }
            None => button.into_any_element(),
        }
    }

    /// What the session shown runs with, as text for the quick panel's header
    /// (design D20): the model's name and, when the agent offers a reasoning
    /// option, the effort's name. `None` without a session.
    #[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
    pub(crate) fn run_labels(&self, cx: &App) -> Option<RunLabels> {
        let store = self.store.read(cx);
        let view = self.view(cx)?;
        let model = store
            .session_model(view)
            .map(|m| m.label.clone())
            .or_else(|| view.model_label())
            .unwrap_or_else(|| "Model".into());
        let reasoning = view.reasoning_option().filter(|o| !o.choices.is_empty());
        let effort = reasoning
            .as_ref()
            .map(|o| (o.current_label(), view.pending_options.contains(&o.id)))
            .filter(|(label, _)| !label.is_empty());
        let efforts = reasoning
            .map(|o| o.choices.into_iter().map(|(_, label)| label).collect())
            .unwrap_or_default();
        Some(RunLabels {
            model,
            model_pending: view.pending_options.contains("model")
                || store.mode_change_pending(view),
            can_pick_model: !store.models(&view.agent_id).is_empty(),
            effort: effort.as_ref().map(|(label, _)| label.clone()),
            efforts,
            effort_pending: effort.is_some_and(|(_, pending)| pending),
        })
    }

    /// The agent mode of the compact composer, as its name in text: a box as
    /// wide as the widest of the agent's mode names (the other names are laid
    /// out at no height beside the shown one), so changing the mode moves
    /// nothing. Click moves to the next mode, Shift+click to the previous one,
    /// like Tab and Shift+Tab. Dimmed and inert while a change is pending.
    fn mode_name(&self, option: &SelectOption, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let key = if option.id.is_empty() {
            "mode"
        } else {
            option.id.as_str()
        };
        let pending = self
            .view(cx)
            .is_some_and(|v| v.pending_options.contains(key));
        let label = option.current_label();
        let tip = format!("Agent mode: {label}");
        let selector = format!("composer-mode:{label}");
        let (chip, text) = (p.chip, p.text);
        let others = option
            .choices
            .iter()
            .filter(|(v, _)| *v != option.current)
            .map(|(_, name)| div().h_0().overflow_hidden().child(name.clone()))
            .collect::<Vec<_>>();
        h_flex()
            .id("s-mode")
            .debug_selector(|| "composer-mode".into())
            .flex_none()
            .h(px(24.))
            .px_2()
            .items_center()
            .rounded(px(Density::HUD_CONTROL_RADIUS))
            .text_xs()
            .text_color(p.muted)
            .cursor_pointer()
            .when(pending, |el| el.opacity(0.6))
            .hover(move |s| s.bg(chip).text_color(text))
            .child(
                v_flex()
                    .child(
                        div()
                            .whitespace_nowrap()
                            .debug_selector(move || selector)
                            .child(label),
                    )
                    .children(others.into_iter().map(|d| d.whitespace_nowrap())),
            )
            .tooltip(move |window, cx| kit::tip_with_stroke(tip.clone(), "tab").build(window, cx))
            .when(!pending, |el| {
                el.on_click(cx.listener(|this, _, window, cx| {
                    this.cycle_session_mode(window.modifiers().shift, cx)
                }))
            })
            .into_any_element()
    }

    // ---- header -------------------------------------------------------------

    /// What the open session contributes to the title bar: `(title, actions)`.
    /// Title is the centred group (back, status, title); the actions (details,
    /// menu, refresh) sit where the global connection status used to be.
    #[expect(
        clippy::too_many_lines,
        reason = "split pending: restructure-gpui-large-modules"
    )]
    pub(super) fn session_chrome(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<(AnyElement, Vec<AnyElement>)> {
        let (view, summary, plan) = {
            let store = self.store.read(cx);
            let session = self.view(cx)?;
            let view = session.shallow();
            let summary = store
                .session_summary(&view.agent_id, &view.session_id)
                .cloned();
            (view, summary, session.plan.clone())
        };
        let summary = summary.as_ref();
        let running = view.running();
        // A delegated session opened before the list knew it has no title
        // yet; take the list's once it refreshes.
        let title = if !view.title.trim().is_empty() {
            view.title.clone()
        } else if self.view(cx)?.effective_title() == Some(None) {
            "Untitled session".to_string()
        } else {
            summary.map_or_else(|| "Untitled session".to_string(), |s| s.display_title())
        };
        let (status_label, status_color) = if view.loading {
            ("Loading", p.status_muted)
        } else if view.error.is_some() {
            ("Failed", p.danger)
        } else if running {
            ("Working", p.running)
        } else {
            ("Ready", p.success)
        };
        let usage = self.context_usage(cx);
        let (agent_id, session_id) = (view.agent_id.clone(), view.session_id.clone());

        let back = kit::title_icon_button(
            "session-back",
            IconName::ArrowLeft,
            if !self.back.is_empty() {
                "Back to parent session"
            } else {
                "Back to sessions"
            },
            p,
        )
        .on_click(cx.listener(|this, _, _, cx| this.go_back(cx)));
        // Copy feedback follows the desktop's copy chips: for 1.2s the chip shows
        // an accent check + "copied" over itself and the tooltip says "Copied".
        let copied = |key: &str| self.copied.as_deref() == Some(key);
        // Workspace prefix: dim text, click copies the full path (shown on hover).
        let workspace = {
            let (path, hover_bg, hover_fg) = (view.cwd.clone(), p.card, p.text);
            let done = copied(COPIED_TITLE_PATH);
            let tip = (!done).then(|| path.clone());
            let dim = p.dim;
            div()
                .id("title-workspace")
                // Occludes the title bar's drag area (see `kit::title_chip`).
                .occlude()
                .relative()
                // Shrinks with the title (down to a few letters) on narrow windows.
                .flex_shrink(1.)
                .min_w(px(28.))
                .max_w(px(180.))
                .px_1()
                .rounded(px(4.))
                .cursor_pointer()
                .text_sm()
                .text_color(p.dim)
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .child(div().truncate().child(workspace_name(&view.cwd)))
                .when(done, |el| el.child(copied_badge(p)))
                .tooltip(move |window, cx| {
                    copy_tooltip(tip.clone(), "Click to copy path", dim, None).build(window, cx)
                })
                .on_mouse_down(MouseButton::Left, kit::claim_press)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                    this.flash_copied(COPIED_TITLE_PATH.into(), cx);
                }))
        };
        // Session ID: a small dim icon after the title; hover shows the ID, click
        // copies it and swaps the icon for an accent check.
        let id_button = {
            let sid = view.session_id.clone();
            let done = copied(COPIED_TITLE_ID);
            let tip = (!done).then(|| sid.clone());
            let dim = p.dim;
            kit::title_chip("title-session-id", p)
                .child(if done {
                    kit::icon(IconName::Check, kit::TITLE_ICON, p.accent)
                } else {
                    kit::icon(
                        IconName::FingerprintPattern,
                        kit::TITLE_ICON,
                        p.dim.opacity(0.8),
                    )
                })
                .tooltip(move |window, cx| {
                    let mono = Some(kit::mono_family(cx));
                    copy_tooltip(tip.clone(), "Click to copy session ID", dim, mono)
                        .build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(sid.clone()));
                    this.flash_copied(COPIED_TITLE_ID.into(), cx);
                }))
        };
        let title = h_flex()
            .gap_1p5()
            .min_w_0()
            .child(back)
            .child(
                div()
                    .id("status-dot")
                    .flex_none()
                    .tooltip(move |window, cx| kit::wrap_tip(status_label).build(window, cx))
                    .child(if running {
                        kit::spinner("hdr-running", 12., status_color).into_any_element()
                    } else {
                        kit::dot(status_color).into_any_element()
                    }),
            )
            .when(!view.cwd.is_empty(), |el| {
                el.child(workspace).child(
                    div()
                        .flex_none()
                        .text_sm()
                        .text_color(p.dim.opacity(0.6))
                        .child("/"),
                )
            })
            .child(
                div()
                    .flex_shrink(1.)
                    .min_w(px(24.))
                    .text_sm()
                    .font_semibold()
                    .truncate()
                    .child(title),
            )
            .child(id_button)
            .into_any_element();

        let details_trigger = {
            kit::title_chip("session-details", p)
                .when(self.details_open, |el| el.bg(p.card))
                .when(!self.details_open, |el| {
                    el.tooltip(move |window, cx| {
                        let text = match usage {
                            Some((used, size)) => {
                                format!("Session details\n{}", kit::context_tip(used, size))
                            }
                            None => "Session details".to_string(),
                        };
                        kit::wrap_tip(text).build(window, cx)
                    })
                })
                .child(
                    usage
                        .and_then(|(used, size)| kit::context_ring(used, size, p))
                        .map_or_else(
                            || {
                                kit::icon(IconName::Info, kit::TITLE_ICON, p.muted)
                                    .into_any_element()
                            },
                            IntoElement::into_any_element,
                        ),
                )
                .on_click(cx.listener(|this, ev: &ClickEvent, _, cx| {
                    if this.dismissed.closed_by("session-details", ev) {
                        return;
                    }
                    this.details_open = !this.details_open;
                    this.menu_open = false;
                    this.plan_open = false;
                    cx.notify();
                }))
        };
        // Usage widget, ported from the desktop app's `SessionUsageBar`: context
        // meter, latest-request / session-total token rings, cost, active time.
        let details_panel = (self.details_open && self.density.has_panels()).then(|| {
            let mono_font = kit::mono_family(cx);
            let mono = move |el: Div| el.font_family(mono_font.clone());
            let section_rule = || kit::divider(p).bg(p.border.opacity(0.6));

            // ---- worktree (desktop details list: branch, checkout, baseline, state)
            let worktree = summary.and_then(|s| s.worktree.clone()).map(|w| {
                let row = |id: &'static str, label: &'static str, value: AnyElement| {
                    h_flex()
                        .id(id)
                        .gap_3()
                        .py_0p5()
                        .text_xs()
                        .child(div().flex_none().text_color(p.muted).child(label))
                        .child(h_flex().flex_1().min_w_0().justify_end().child(value))
                };
                let text = |s: String, color: Hsla| {
                    mono(div()).min_w_0().truncate().text_color(color).child(s).into_any_element()
                };
                let usable = w.lifecycle.as_deref().is_none_or(|l| l == "ready");
                let checkout = w.checkout_path.clone().filter(|c| !c.is_empty()).map(|path| {
                    let done = self.copied.as_deref() == Some(COPIED_DETAILS_CHECKOUT);
                    let (hover, tip) = (p.card_hover, path.clone());
                    h_flex()
                        .id("details-checkout")
                        .debug_selector(|| "details-checkout".into())
                        .min_w_0()
                        .gap_1()
                        .px_1()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .child(text(path.clone(), p.text))
                        .child(kit::icon(
                            if done { IconName::Check } else { IconName::Copy },
                            12.,
                            if done { p.success } else { p.dim },
                        ))
                        .tooltip(move |window, cx| {
                            let tip = if done { "Copied".to_string() } else { format!("Copy checkout path\n{tip}") };
                            kit::wrap_tip(tip).build(window, cx)
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                            this.flash_copied(COPIED_DETAILS_CHECKOUT.into(), cx);
                        }))
                        .into_any_element()
                });
                v_flex()
                    .gap_0p5()
                    .child(row(
                        "wt-branch",
                        "Worktree branch",
                        text(w.branch.clone().unwrap_or_else(|| "Unknown".into()), p.text),
                    ))
                    .children(checkout.map(|c| row("wt-checkout", "Checkout", c)))
                    .children(w.baseline_mode.clone().map(|b| {
                        row("wt-baseline", "Baseline", text(b.replace('_', " "), p.text))
                    }))
                    .children(w.lifecycle.clone().map(|l| {
                        row(
                            "wt-state",
                            "Worktree state",
                            text(l, if usable { p.text } else { p.warn }),
                        )
                    }))
                    .when(w.handed_off_to.is_some(), |el| {
                        el.child(row("wt-handed-off", "Handed off", text("Yes".into(), p.text)))
                    })
            });

            // ---- context
            let context = usage.map(|(used, size)| {
                let exact = format!("{} / {} context tokens", usage::format_exact(used), if size > 0 { usage::format_exact(size) } else { "unknown".into() });
                let row = h_flex().id("usage-context").gap_2().text_xs().text_color(p.muted).child(mono(div()).child("Context"));
                let row = if size > 0 {
                    let frac = (used as f32 / size as f32).clamp(0., 1.);
                    row.child(
                        div().flex_1().min_w(px(16.)).h(px(5.)).rounded_full().bg(p.card_hover).child(
                            div().h_full().rounded_full().w(relative(frac.max(0.01))).bg(p.accent),
                        ),
                    )
                    .child(mono(div()).font_semibold().text_color(p.text).child(format!("{:.0}%", frac * 100.)))
                    .child(mono(div()).child(format!("{} free", usage::format_tokens(size.saturating_sub(used)))))
                } else {
                    row.child(div().flex_1()).child(mono(div()).font_semibold().text_color(p.text).child(format!("{} tokens", usage::format_tokens(used))))
                };
                row.tooltip(move |window, cx| kit::wrap_tip(exact.clone()).build(window, cx))
            });

            // ---- token rings
            let breakdown = view.breakdown;
            let want_totals = self.usage_totals;
            let (has_latest, has_totals) = (breakdown.is_some_and(|b| b.latest.is_some()), breakdown.is_some_and(|b| b.totals.is_some()));
            let totals = (want_totals && has_totals) || !has_latest;
            let counts = breakdown.and_then(|b| if totals { b.totals } else { b.latest });
            let partial = totals && breakdown.is_some_and(|b| b.partial);
            let selected = self.usage_hovered.or(self.usage_pinned);
            let pinned = self.usage_pinned;
            let help = || {
                div()
                    .id("usage-help")
                    .flex_none()
                    .cursor_pointer()
                    .child(kit::icon(IconName::Info, 13., p.muted))
                    .tooltip(|window, cx| {
                        kit::wrap_tip(
                            "Request token usage is separate from current context occupancy. Cache reads reuse a prefix; cache writes create a cache entry. Reported zeros do not establish provider support. Select a category to inspect its exact count.",
                        )
                        .build(window, cx)
                    })
            };
            let breakdown_view = counts.map(|counts| {
                let scope_button = |id: &'static str, label: &'static str, on: bool, enabled: bool, to_totals: bool| {
                    let hover = p.card_hover;
                    div()
                        .id(id)
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .text_xs()
                        .when(on, |el| el.bg(p.card_hover).text_color(p.text).shadow_sm())
                        .when(!on, |el| el.text_color(p.muted))
                        .when(enabled && !on, |el| el.cursor_pointer().hover(move |s| s.bg(hover.opacity(0.5))))
                        .when(!enabled, |el| el.opacity(0.5))
                        .child(label)
                        .when(enabled, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                this.usage_totals = to_totals;
                                this.usage_pinned = None;
                                this.usage_hovered = None;
                                cx.notify();
                            }))
                        })
                };
                let heading = h_flex()
                    .justify_between()
                    .child(
                        h_flex()
                            .p_0p5()
                            .gap_0p5()
                            .rounded(px(8.))
                            .bg(p.bg)
                            .border_1()
                            .border_color(p.border.opacity(0.6))
                            .child(scope_button("usage-latest", "Latest request", !totals, has_latest, false))
                            .child(scope_button("usage-totals", "Session totals", totals, has_totals, true)),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .when(partial, |el| {
                                el.child(
                                    div()
                                        .id("usage-partial")
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(p.warn)
                                        .child("Partial")
                                        .tooltip(|window, cx| kit::wrap_tip("Some requests did not report complete usage").build(window, cx)),
                                )
                            })
                            .child(help()),
                    );
                let [input, output] = usage::charts(&counts, partial);
                let columns = h_flex()
                    .items_start()
                    .child(usage_ring(&input, selected, pinned, p, cx).flex_1())
                    .child(div().w(px(1.)).self_stretch().bg(p.border.opacity(0.6)))
                    .child(usage_ring(&output, selected, pinned, p, cx).flex_1());
                v_flex().gap_2().child(heading).child(columns)
            });

            // ---- cost + activity
            let cost = usage::cost_lines(view.accounting.as_ref(), None);
            let line = |id: SharedString, label: SharedString, value: AnyElement, title: SharedString| {
                h_flex()
                    .id(id)
                    .justify_between()
                    .gap_3()
                    .py_1()
                    .text_xs()
                    .child(div().text_color(p.muted).child(label))
                    .child(value)
                    .tooltip(move |window, cx| kit::wrap_tip(title.clone()).build(window, cx))
            };
            let cost_rows: Vec<_> = cost
                .into_iter()
                .enumerate()
                .map(|(ix, c)| {
                    let color = match c.tone {
                        usage::Tone::Warn => p.warn,
                        usage::Tone::Muted => p.muted,
                        usage::Tone::Normal => p.text,
                    };
                    let value = mono(h_flex())
                        .font_semibold()
                        .text_color(color)
                        .children(c.prefix.map(|pre| div().text_color(p.dim).mr_0p5().child(pre)))
                        .child(c.value)
                        .into_any_element();
                    line(SharedString::from(format!("usage-cost-{ix}")), c.label.into(), value, c.title.into())
                })
                .collect();
            let live = view.active_started_at;
            let active_value = mono(h_flex())
                .gap_1p5()
                .font_semibold()
                .text_color(p.text)
                .when(live.is_some(), |el| el.child(kit::dot(p.running).size(px(6.))))
                .child(kit::live_duration("usage-active", view.active_work_ms, live))
                .when(counts.is_none(), |el| el.child(help()))
                .into_any_element();

            v_flex()
                .id("session-details-panel")
                .absolute()
                .top(px(32.))
                .right_0()
                .w(px(400.))
                .p_3()
                .gap_2p5()
                .rounded(px(12.))
                .bg(p.surface)
                .border_1()
                .border_color(p.border)
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.dismissed.record("session-details", ev);
                    this.details_open = false;
                    this.usage_hovered = None;
                    cx.notify();
                }))
                .child(
                    h_flex()
                        .justify_between()
                        .child(div().text_size(kit::rpx(11.)).font_semibold().text_color(p.dim).child("SESSION"))
                        .child(h_flex().gap_1p5().text_xs().font_medium().text_color(p.text).child(kit::dot(status_color)).child(status_label)),
                )
                .when_some(worktree, |el, w| el.child(w).child(section_rule()))
                .children(context)
                .children(breakdown_view)
                .when(!cost_rows.is_empty(), |el| el.child(section_rule()).children(cost_rows))
                .child(section_rule())
                .child(line("usage-active-row".into(), "Active".into(), active_value, "Time spent actively processing prompts".into()))
        });

        let menu_trigger = kit::title_icon_button(
            "session-menu",
            IconName::EllipsisVertical,
            "Session actions",
            p,
        )
        .debug_selector(|| "header-session-menu".into())
        .when(self.menu_open, |el| el.bg(p.card))
        .on_click(cx.listener(|this, ev: &ClickEvent, _, cx| {
            if this.dismissed.closed_by("session-menu", ev) {
                return;
            }
            this.menu_open = !this.menu_open;
            this.details_open = false;
            this.plan_open = false;
            cx.notify();
        }));
        let menu_panel = self.menu_open.then(|| {
            let (can_create_worktree, can_handoff_worktree, developer) = {
                let store = self.store.read(cx);
                let skey = SessionKey::new(&agent_id, &session_id);
                let busy = store.worktree_pending(&skey);
                (
                    !busy && store.can_create_worktree(&skey, cx),
                    !busy && store.can_handoff_worktree(&skey, cx),
                    store.prefs().developer_mode,
                )
            };
            let (debug_agent, debug_session) = (agent_id.clone(), session_id.clone());
            let (pinned, resolved, archived) = summary
                .map(|s| (s.pinned, s.resolved, s.archived))
                .unwrap_or_default();
            let item = |id: &'static str, icon: IconName, label: String| {
                kit::menu_item(id, icon, label, p)
            };
            let (a1, s1) = (agent_id.clone(), session_id.clone());
            let (a2, s2) = (agent_id.clone(), session_id.clone());
            let (a3, s3) = (agent_id.clone(), session_id.clone());
            let (cwd, sid) = (view.cwd.clone(), session_id.clone());
            let checkout = summary
                .and_then(|s| s.worktree.as_ref())
                .and_then(|w| w.checkout_path.clone())
                .filter(|c| !c.is_empty());
            v_flex()
                .id("session-menu-panel")
                .absolute()
                .top(px(32.))
                .right_0()
                .w(px(220.))
                .p_1()
                .rounded(px(12.))
                .bg(p.surface)
                .border_1()
                .border_color(p.border)
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.dismissed.record("session-menu", ev);
                    this.menu_open = false;
                    cx.notify();
                }))
                .children({
                    let key = SessionKey::new(&view.agent_id, &view.session_id);
                    let local = !view.loading && view.error.is_none() && view.remote_link.is_none();
                    super::session_titles::TitleMenuRow::new(&self.store, key, local, cx)
                        .map(|row| row.panel(|pane| pane.menu_open = false, cx))
                })
                .child(
                    item(
                        "m-pin",
                        IconName::Pin,
                        if pinned { "Unpin" } else { "Pin" }.into(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.menu_open = false;
                        this.store
                            .update(cx, |s, cx| s.set_pinned(&a1, &s1, !pinned, cx));
                    })),
                )
                .child(
                    item(
                        "m-resolve",
                        IconName::CircleCheck,
                        if resolved { "Reopen" } else { "Mark resolved" }.into(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.menu_open = false;
                        this.store.update(cx, |s, cx| {
                            s.set_lifecycle(&a2, &s2, Some(!resolved), None, cx)
                        });
                    })),
                )
                .child(
                    item(
                        "m-archive",
                        IconName::Archive,
                        if archived { "Unarchive" } else { "Archive" }.into(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.menu_open = false;
                        this.store.update(cx, |s, cx| {
                            s.set_lifecycle(&a3, &s3, None, Some(!archived), cx)
                        });
                    })),
                )
                .when(can_create_worktree || can_handoff_worktree, |el| {
                    el.child(div().my_1().child(kit::divider(p)))
                })
                .when(can_create_worktree, |el| {
                    el.child(
                        item(
                            "m-worktree-new",
                            IconName::GitBranchPlus,
                            "New worktree session".into(),
                        )
                        .on_click(cx.listener(|_this, _, _window, cx| {
                            cx.emit(SessionPaneEvent::Worktree(WorktreeAction::Create))
                        })),
                    )
                })
                .when(can_handoff_worktree, |el| {
                    el.child(
                        item(
                            "m-worktree-handoff",
                            IconName::GitBranch,
                            "Hand off worktree".into(),
                        )
                        .on_click(cx.listener(|_this, _, _window, cx| {
                            cx.emit(SessionPaneEvent::Worktree(WorktreeAction::Handoff))
                        })),
                    )
                })
                .child(div().my_1().child(kit::divider(p)))
                // Like the desktop menu: copy items stay open and read "Copied" for a moment.
                .when(!cwd.is_empty(), |el| {
                    let done = self.copied.as_deref() == Some(COPIED_MENU_PATH);
                    el.child(
                        item(
                            "m-copy-path",
                            if done {
                                IconName::Check
                            } else {
                                IconName::FolderOpen
                            },
                            if done { "Copied" } else { "Copy project path" }.into(),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(cwd.clone()));
                            this.flash_copied(COPIED_MENU_PATH.into(), cx);
                        })),
                    )
                })
                .when_some(checkout, |el, checkout| {
                    let done = self.copied.as_deref() == Some(COPIED_MENU_CHECKOUT);
                    el.child(
                        item(
                            "m-copy-checkout",
                            if done {
                                IconName::Check
                            } else {
                                IconName::GitBranch
                            },
                            if done { "Copied" } else { "Copy checkout path" }.into(),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(checkout.clone()));
                            this.flash_copied(COPIED_MENU_CHECKOUT.into(), cx);
                        })),
                    )
                })
                .child({
                    let done = self.copied.as_deref() == Some(COPIED_MENU_ID);
                    item(
                        "m-copy-id",
                        if done {
                            IconName::Check
                        } else {
                            IconName::FingerprintPattern
                        },
                        if done { "Copied" } else { "Copy session ID" }.into(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(sid.clone()));
                        this.flash_copied(COPIED_MENU_ID.into(), cx);
                    }))
                })
                // Developer mode: the session's protocol traffic, full size.
                .when(developer, |el| {
                    el.child(div().my_1().child(kit::divider(p))).child(
                        item("m-debug-events", IconName::Bug, "Debug events…".into())
                            .debug_selector(|| "m-debug-events".into())
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(SessionPaneEvent::DebugEvents {
                                    agent: debug_agent.clone(),
                                    session: debug_session.clone(),
                                })
                            })),
                    )
                })
        });

        // Plan: icon + `done/total`, items in a popover.
        let plan_el = crate::session::PlanDigest::from_entries(&plan).map(|digest| {
            let (done, total) = (digest.done, digest.total);
            let open = self.plan_open;
            let current = digest.current().map(|e| e.content.clone());
            let hover = p.card;
            let trigger = h_flex()
                .id("plan-toggle")
                // Occludes the title bar's drag area (see `kit::title_chip`).
                .occlude()
                .flex_none()
                .h(px(kit::TITLE_BTN))
                .px_1p5()
                .gap_1()
                .rounded(px(6.))
                .cursor_pointer()
                .text_xs()
                .text_color(p.muted)
                .hover(move |s| s.bg(hover))
                .on_mouse_down(MouseButton::Left, kit::claim_press)
                .when(open, |el| el.bg(p.card))
                .child(kit::icon(
                    IconName::ListChecks,
                    16.,
                    if done == total { p.success } else { p.accent },
                ))
                .child(
                    div()
                        .font_family(kit::mono_family(cx))
                        .child(format!("{done}/{total}")),
                )
                .when(!open, |el| {
                    el.tooltip(move |window, cx| {
                        let text = match &current {
                            Some(c) => format!("Plan · {done}/{total}\n{c}"),
                            None => format!("Plan · {done}/{total}"),
                        };
                        kit::wrap_tip(text).build(window, cx)
                    })
                })
                .on_click(cx.listener(|this, ev: &ClickEvent, _, cx| {
                    if this.dismissed.closed_by("plan", ev) {
                        return;
                    }
                    this.plan_open = !this.plan_open;
                    this.details_open = false;
                    this.menu_open = false;
                    cx.notify();
                }));
            let panel = open.then(|| {
                v_flex()
                    .id("plan-panel")
                    .absolute()
                    .top(px(32.))
                    .right_0()
                    .w(px(380.))
                    .max_h(px(420.))
                    .overflow_y_scroll()
                    .p_3()
                    .gap_1p5()
                    .rounded(px(12.))
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border)
                    .shadow_lg()
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        this.dismissed.record("plan", ev);
                        this.plan_open = false;
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .justify_between()
                            .pb_1()
                            .child(
                                div()
                                    .text_size(kit::rpx(11.))
                                    .font_semibold()
                                    .text_color(p.dim)
                                    .child("PLAN"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(kit::mono_family(cx))
                                    .text_color(p.muted)
                                    .child(format!("{done}/{total}")),
                            ),
                    )
                    .children(plan.iter().map(|e| {
                        let (icon, color) = kit::plan_entry_mark(&e.status, p);
                        h_flex()
                            .items_start()
                            .gap_2()
                            .text_xs()
                            .child(div().pt(px(2.)).child(kit::icon(icon, 12., color)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .when(e.status == "completed", |el| {
                                        el.text_color(p.dim).line_through()
                                    })
                                    .when(e.status == "in_progress", |el| {
                                        el.text_color(p.text).font_medium()
                                    })
                                    .when(
                                        e.status != "completed" && e.status != "in_progress",
                                        |el| el.text_color(p.muted),
                                    )
                                    .child(e.content.clone()),
                            )
                    }))
                    .map(|el| self.smooth_scroll.region("plan-panel", el))
            });
            div()
                .relative()
                .flex_none()
                .child(trigger)
                .children(panel.map(|p| deferred(p).with_priority(1)))
                .into_any_element()
        });

        // The context ring and the details panel are the main window's.
        let details = self.density.has_panels().then(|| {
            div()
                .relative()
                .flex_none()
                .child(details_trigger)
                .children(details_panel.map(|p| deferred(p).with_priority(1)))
                .into_any_element()
        });
        let right = plan_el
            .into_iter()
            .chain(details)
            .chain([
                div()
                    .relative()
                    .flex_none()
                    .child(menu_trigger)
                    .children(menu_panel.map(|p| deferred(p).with_priority(1)))
                    .into_any_element(),
                kit::title_icon_button(
                    "session-refresh",
                    IconName::RefreshCw,
                    "Refresh session",
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.reload(cx);
                    this.transcript.list.set_follow_mode(FollowMode::Tail);
                }))
                .into_any_element(),
            ])
            .collect();
        Some((title, right))
    }

    // ---- composer -----------------------------------------------------------

    fn session_options_panel(
        &self,
        mode: Option<&SelectOption>,
        control: bool,
        pending: &HashSet<String>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let section = |title: &'static str| {
            div()
                .text_xs()
                .font_semibold()
                .text_color(p.dim)
                .child(title)
        };
        let delivery = self.delivery;
        v_flex()
            .id("session-options-panel")
            .absolute()
            .bottom(px(40.))
            .left_0()
            .w(px(340.))
            .p_3()
            .gap_2()
            .rounded(px(12.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .occlude()
            .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                this.dismissed.record("session-options", ev);
                this.options_open = false;
                this.restore_focus(window, cx);
                cx.notify();
            }))
            .child(div().text_sm().font_semibold().child("Session options"))
            .when_some(mode, |el, m| {
                let key = if m.id.is_empty() {
                    "mode".to_string()
                } else {
                    m.id.clone()
                };
                el.child(section("Mode")).child(segmented(
                    "s-mode",
                    m,
                    pending.contains(&key),
                    p,
                    cx,
                ))
            })
            .when(control, |el| {
                el.child(div().pt_1().child(kit::divider(p)))
                    .child(section("Message delivery"))
                    .child(
                        kit::segment_bar(p)
                            .child(
                                kit::segment("dl-steer", delivery == Delivery::Steer, p)
                                    .flex_1()
                                    .icon(IconName::Navigation)
                                    .label("Steer")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.delivery = Delivery::Steer;
                                        this.restore_focus(window, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                kit::segment("dl-queue", delivery == Delivery::Queue, p)
                                    .flex_1()
                                    .icon(IconName::Plus)
                                    .label("Queue")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.delivery = Delivery::Queue;
                                        this.restore_focus(window, cx);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(div().text_xs().text_color(p.muted).child(
                        if delivery == Delivery::Queue {
                            "Queued messages are delivered after the current turn finishes."
                        } else {
                            "Steering interrupts the current turn with your message."
                        },
                    ))
            })
            .children(self.delegate_option_row(p, cx).map(|row| {
                v_flex()
                    .gap_2()
                    .child(div().pt_1().child(kit::divider(p)))
                    .child(row)
            }))
            .when(
                mode.is_none() && !control && self.delegate_option_row(p, cx).is_none(),
                |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .child("This agent exposes no session options."),
                    )
                },
            )
    }

    fn session_composer(
        &mut self,
        view: &SessionView,
        control: bool,
        p: &Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let slash_list = self
            .slash_list(window, cx)
            .map(|list| self.render_slash_list(&list, p, cx));
        let slash_hint = self
            .slash_hint(cx)
            .map(|(name, hint)| self.render_slash_hint(name, hint, p, cx));
        let running = view.running();
        let loading = view.loading;
        let has_text = !self.prompt.read(cx).value().trim().is_empty();
        let has_draft = has_text || !self.attachments.is_empty();
        let connected = self
            .store
            .read(cx)
            .runtime(&view.agent_id)
            .is_some_and(|rt| rt.is_connected());
        let blocked = loading || view.error.is_some() || !connected;
        let pending = view.pending_options.clone();
        let mode = view.mode_option();

        let plus = super::start::add_menu(
            "s-attach",
            toolbar_button("s-attach", p).debug_selector(|| "composer-attach".into()),
            p,
            cx,
        );

        // A compact composer is one line at rest: no options panel.
        let compact = self.density.is_compact();
        let model_button = (!compact).then(|| self.model_picker_button(p, cx));
        // Only an agent that offers modes has one to show: its name in the
        // composer, and its colour on the pill's outline (design D20).
        let compact_mode = mode
            .as_ref()
            .filter(|m| compact && !m.choices.is_empty() && !m.current_label().is_empty());
        let mode_name = compact_mode.map(|m| self.mode_name(m, p, cx));
        let mode_outline = compact_mode.map(|m| {
            mode_tone(m.choices.iter().map(|(v, _)| v.as_str()), &m.current, p)
                .opacity(MODE_OUTLINE_STRENGTH)
        });
        let options =
            (!compact).then(|| self.options_control(mode.as_ref(), control, &pending, p, cx));

        let mcp_chips = super::mcp_composer::chip_row(self, p, cx).map(|s| s.pt_1p5());
        let attachments = super::preview::attachment_strip(self, p, cx).map(|s| s.pt_1p5());

        // Right side: stop / send, like the desktop composer.
        let actions = self.composer_actions(running, control, has_draft, blocked, cx);

        // While the command list shows, its keys come first (`slash_keys`).
        let input = self
            .slash_keys(div().relative(), cx)
            // The id lets a test or a film scene click it by name; a plain
            // id is not found by `find` unless the element is observed too
            // (inert without the kit's `test-support` feature).
            .id("composer-input")
            .test_support()
            .debug_selector(|| "composer-input".into())
            .children(slash_list.map(|list| deferred(list).with_priority(1)))
            .px_1()
            .when(!compact, |el| el.min_h(px(64.)))
            .when(compact, |el| el.flex_1().min_w_0())
            .capture_action(cx.listener(|this, a: &Enter, window, cx| {
                // A compact composer always sends on Enter and breaks the
                // line on Shift+Enter, whatever the main window's setting.
                let send = if this.density.is_compact() {
                    crate::store::SendShortcut::Enter
                } else {
                    this.store.read(cx).prefs().send_shortcut
                };
                if this.density.is_compact() && a.secondary {
                    // Cmd/Ctrl+Enter hands the session to the main window.
                    cx.stop_propagation();
                    cx.emit(SessionPaneEvent::OpenInMain);
                } else if send.submits(a.shift, a.secondary) {
                    cx.stop_propagation();
                    this.send_session_prompt(window, cx);
                }
            }))
            // Tab cycles modes instead of indenting (captured before the textarea).
            .capture_action(cx.listener(|this, _: &IndentInline, _, cx| {
                cx.stop_propagation();
                this.cycle_session_mode(false, cx);
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, _, cx| {
                cx.stop_propagation();
                this.cycle_session_mode(true, cx);
            }))
            // The compact composer is the quick panel's, in its palette:
            // placeholder, selection and caret too.
            .when(compact, |el| el.child(kit::input_colours(&self.prompt, p)))
            .child(
                Textarea::new(&self.prompt)
                    .appearance(false)
                    .on_paste(super::start::paste_handler(cx)),
            );

        // The HUD's composer floats: a pill of faint white over the glass
        // (the pane's own surface where there is none), lit along its top
        // edge by a 1 px highlight instead of a border.
        // The compact pill is one row: as much room above it as below, so
        // its buttons, input and mode share the pill's centre line. The main
        // window's composer keeps less above its input than below its toolbar.
        v_flex()
            .relative()
            .w_full()
            .when(compact, |el| el.py(px(6.)))
            .when(!compact, |el| el.pt_1().pb_2())
            .px_2()
            .gap_1p5()
            .rounded(px(self.density.composer_radius()))
            .bg(if compact && self.glass {
                p.chip
            } else {
                p.surface
            })
            .when(!compact, |el| el.border_1().border_color(p.border))
            // An agent with modes: a 1 px outline all round in the mode's
            // tone, and no highlight. The border is there whatever the mode,
            // so changing it moves nothing.
            .when_some(mode_outline, |el, tone| {
                el.debug_selector(|| "composer-outline".into())
                    .border_1()
                    .border_color(tone)
            })
            .when(compact && mode_outline.is_none(), |el| {
                el.child(
                    div()
                        .debug_selector(|| "composer-highlight".into())
                        .absolute()
                        .top_0()
                        .left(px(14.))
                        .right(px(14.))
                        .h(px(1.))
                        // A bevel: a light edge on the pill, faint on dark glass
                        // and bright on light glass, where the pill is a grey.
                        .bg(white().opacity(if p.dark { 0.22 } else { 0.85 })),
                )
            })
            // No shadow on a material: it would lie on the glass as a dark smudge.
            .when(!(compact && self.glass), |el| el.shadow_md())
            .children(slash_hint)
            .when_some(self.attach_error.clone(), |el, err| {
                el.child(
                    h_flex()
                        .gap_1p5()
                        .px_1()
                        .pt_1()
                        .text_xs()
                        .text_color(p.danger)
                        .child(kit::icon(IconName::CircleAlert, 13., p.danger))
                        .child(div().flex_1().child(err))
                        .child(
                            kit::icon_button("s-dismiss-attach", IconName::X, "Dismiss")
                                .xsmall()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.attach_error = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .map(|el| {
                if compact {
                    el.child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(plus)
                            .child(input)
                            .children(mode_name)
                            .child(actions),
                    )
                    .children(mcp_chips)
                    .children(attachments)
                } else {
                    el.child(input)
                        .children(mcp_chips)
                        .children(attachments)
                        .child(
                            h_flex()
                                .gap_2()
                                .pt_2()
                                .border_t_1()
                                .border_color(p.border.opacity(0.6))
                                .child(plus)
                                .children(model_button)
                                .children(options)
                                .child(div().flex_1())
                                .child(actions),
                        )
                }
            })
    }

    /// The Options button with its panel, for the comfortable composer.
    fn options_control(
        &self,
        mode: Option<&SelectOption>,
        control: bool,
        pending: &HashSet<String>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let options_button = toolbar_button("s-options", p)
            .child(kit::icon(IconName::Settings2, 14., p.muted))
            .child("Options")
            .child(kit::icon(IconName::ChevronDown, 13., p.dim))
            .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                if this.dismissed.closed_by("session-options", ev) {
                    return;
                }
                this.options_open = !this.options_open;
                if !this.options_open {
                    this.restore_focus(window, cx);
                }
                cx.notify();
            }));
        let options_button: AnyElement =
            match mode.as_ref().filter(|m| !m.current_label().is_empty()) {
                Some(m) => {
                    let tone = mode_tone(m.choices.iter().map(|(v, _)| v.as_str()), &m.current, p);
                    badged_tone(options_button, &m.current_label(), tone, p).into_any_element()
                }
                None => options_button.into_any_element(),
            };
        div()
            .debug_selector(|| "composer-options".into())
            .relative()
            .child(options_button)
            .when(self.options_open, |el| {
                el.child(
                    deferred(self.session_options_panel(mode, control, pending, p, cx))
                        .with_priority(1),
                )
            })
    }

    /// Stop / send (steer / queue while a run is active) at the composer's end.
    fn composer_actions(
        &self,
        running: bool,
        control: bool,
        has_draft: bool,
        blocked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let stop = kit::button("stop-turn")
            .ghost()
            .icon(IconName::Square)
            .tooltip("Stop agent")
            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)));
        // Whichever it is, it is one box at the composer's end.
        let actions = if running && (!control || !has_draft) {
            kit::button("stop-primary")
                .primary()
                .icon(IconName::Square)
                .tooltip("Stop agent")
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
                .into_any_element()
        } else if running && control {
            let queue = self.delivery == Delivery::Queue;
            h_flex()
                .gap_1p5()
                .child(stop)
                .child(
                    kit::button("send-turn")
                        .primary()
                        .icon(if queue {
                            IconName::Plus
                        } else {
                            IconName::Navigation
                        })
                        .label(if queue { "Queue" } else { "Steer" })
                        .inactive(blocked)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.send_session_prompt(window, cx)),
                        ),
                )
                .into_any_element()
        } else {
            kit::button("send-turn")
                .primary()
                .icon(IconName::SendHorizontal)
                .tooltip("Send reply")
                .inactive(blocked || !has_draft)
                .on_click(cx.listener(|this, _, window, cx| this.send_session_prompt(window, cx)))
                .into_any_element()
        };
        div()
            .debug_selector(|| "composer-send".into())
            .child(actions)
            .into_any_element()
    }

    // ---- page ---------------------------------------------------------------

    #[expect(
        clippy::too_many_lines,
        reason = "split pending: restructure-gpui-large-modules"
    )]
    pub(super) fn render_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = self.palette(cx);
        let find_bar = self.find_bar(&p, cx);
        self.sync_diff_cards(cx);
        let store = self.store.read(cx);
        let Some(session) = self.session.clone() else {
            return div().into_any_element();
        };
        let open = session.read(cx);
        let view = &open.view;

        let key = format!("{}/{}", view.agent_id, view.session_id);
        let (agent_id, session_id) = (view.agent_id.clone(), view.session_id.clone());
        let control = open.can_control_run();
        let running = view.running();
        let loading = view.loading;
        let error = view.error.clone();
        let error_details = view.error_details.clone();
        if !view.loading {
            crate::telemetry::session_rendered(&view.session_id, view.items.len());
        }
        let history_more = view.history_more;
        let history_loading = view.history_loading;
        let history_error = view.history_error.clone();
        let empty = view.items.is_empty();
        let requests: Vec<String> = self.cards.read(cx).keys(
            &super::inbox::RequestFilter::Session(SessionKey::new(&agent_id, &session_id)),
            cx,
        );
        let (act_title, act_preview) = activity(view);
        // Untruncated shell command of the running tool, for the bar's tooltip.
        let act_full = match view.items.last().map(|i| &i.kind) {
            Some(ItemKind::Work(entries)) => match entries.last() {
                Some(WorkEntry::Tool(call)) if call.running() => {
                    call.command().map(|c| workspace_relative(&c, &view.cwd))
                }
                _ => None,
            },
            _ => None,
        };

        let turn_end = view.turn_ends();
        let reverted_from = view.reverted_from();
        // Desktop: forks only from settled, live turns while nothing else runs.
        let skey = SessionKey::new(&agent_id, &session_id);
        let fork_ready = store.session_supports_fork(&skey, cx)
            && !store.fork_pending(&skey)
            && !running
            && !loading
            && !view.undo_pending;
        let fork_points: HashSet<usize> = if fork_ready {
            turn_end
                .keys()
                .copied()
                .filter(|ix| reverted_from.is_none_or(|r| *ix < r))
                .filter(|ix| view.fork_point(*ix).is_some())
                .collect()
        } else {
            HashSet::new()
        };
        let diff_open = self
            .turn_diff_range(cx)
            .and_then(|r| turn_end.keys().copied().filter(|ix| r.contains(ix)).max());
        let diff_card_h =
            diff_card_heights(&self.diff_cards, &self.expanded, self.density, window, cx);
        let rc = Rc::new(RenderCtx {
            p,
            syntax: crate::theme::syntax(&p),
            weak: cx.entity().downgrade(),
            density: self.density,
            smooth_scroll: self.smooth_scroll.clone(),
            expanded: self.expanded.clone(),
            running,
            last_turn_start: view.last_turn_start(),
            last_ix: view.items.len().saturating_sub(1),
            turn_end,
            copied: self.copied.clone(),
            block_scrolls: self.transcript.block_scrolls.clone(),
            diff_card_h,
            diff_cards: self.diff_cards.clone(),
            cwd: view.cwd.clone(),
            turn_user: view.turn_users(),
            undo_ready: open.supports_undo() && !running && !loading && !view.undo_pending,
            undoable: view.undoable(),
            redo_target: view.redo_target().map(str::to_owned),
            fork_points,
            diff_open,
            reverted_from,
            agent_id: view.agent_id.clone(),
            delegations: view.delegations.clone(),
            stream_fade: store.prefs().stream_fade.unwrap_or(true),
            md: self.transcript.md.clone(),
            references: Some(md::ReferenceLinks {
                store: self.store.downgrade(),
                pane: cx.entity().downgrade(),
                session: skey,
            }),
            tool_content: open.supports_tool_content(),
            developer: store.prefs().developer_mode,
            rem: window.rem_size(),
            sans: kit::sans_family(cx),
            mono: kit::mono_family(cx),
            mono_scale: kit::mono_scale(cx),
            radius: kit::radius(cx),
        });
        self.transcript.sync(&key, &view.items, &rc);
        if !self.transcript.scroll_hooked {
            self.transcript.scroll_hooked = true;
            let weak = cx.entity().downgrade();
            self.transcript.list.set_scroll_handler(move |ev, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    // Near the top: fetch the preceding turns (no-op when none are left).
                    if ev.visible_range.start <= 2 {
                        this.load_older(cx);
                    }
                    cx.notify()
                });
            });
        }

        // A transcript that doesn't fill the viewport can't be scrolled, so the
        // scroll handler never fires: keep pulling older pages while the first
        // item is on screen (after layout; deferred out of render).
        if history_more
            && !history_loading
            && history_error.is_none()
            && self.transcript.list.item_is_above_viewport(0) == Some(false)
        {
            cx.on_next_frame(window, |this, _, cx| this.load_older(cx));
        }

        // Snapshot what the composer/header need before borrowing self mutably.
        let view_snapshot = view.shallow();

        // Title, status, and actions live in the title bar (`session_chrome`);
        // only the context strip stays on the page.

        // ---- transcript
        let items = self.transcript.items.clone();
        let at_bottom = self.transcript.at_bottom();
        let composer_h = self.transcript.composer_h.get();
        let transcript: AnyElement = if loading && empty {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .text_sm()
                .text_color(p.dim)
                .child(kit::spinner("loading", 20., p.accent))
                .child("Loading transcript…")
                .into_any_element()
        } else if let Some(err) = error.clone().filter(|_| empty) {
            let details_open = self.expanded.contains(ERROR_DETAILS_KEY);
            let copied = self.copied.as_deref() == Some(COPIED_ERROR_DETAILS);
            let details_panel = error_details.clone().filter(|_| details_open).map(|text| {
                div()
                    .id("load-error-details")
                    .w_full()
                    .max_w(px(self.density.column_max()))
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .px_4()
                    .py_3()
                    .rounded(px(10.))
                    .bg(p.card)
                    .border_1()
                    .border_color(p.border)
                    .font_family(kit::mono_family(cx))
                    .text_size(kit::mono_px(cx, 12.))
                    .text_color(p.muted)
                    .whitespace_normal()
                    .children(
                        text.lines()
                            .map(|l| div().min_h(px(14.)).child(l.to_string()))
                            .collect::<Vec<_>>(),
                    )
                    .map(|el| self.smooth_scroll.region("load-error-details", el))
            });
            let actions = h_flex()
                .gap_2()
                .child(
                    kit::button("retry-load")
                        .label("Retry")
                        .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                )
                .when_some(error_details, |el, text| {
                    el.child(
                        kit::button("toggle-load-error-details")
                            .label(if details_open {
                                "Hide details"
                            } else {
                                "Show details"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.expanded.remove(ERROR_DETAILS_KEY) {
                                    this.expanded.insert(ERROR_DETAILS_KEY.into());
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        kit::button("copy-load-error-details")
                            .icon(if copied {
                                IconName::Check
                            } else {
                                IconName::Copy
                            })
                            .label(if copied { "Copied" } else { "Copy details" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                                this.flash_copied(COPIED_ERROR_DETAILS.into(), cx);
                            })),
                    )
                });
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_3()
                .px_8()
                .text_sm()
                .text_color(p.danger)
                .child(kit::icon(IconName::CircleAlert, 18., p.danger))
                .child(div().text_center().child(err))
                .child(actions)
                .children(details_panel)
                .into_any_element()
        } else if empty {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_1()
                .px_8()
                .text_color(p.dim)
                .child(div().text_sm().font_semibold().text_color(p.muted).child("No conversation yet"))
                .child(div().text_xs().text_center().child("Send a prompt below to start streaming messages, reasoning, and activities into this view."))
                .into_any_element()
        } else {
            let rc2 = rc.clone();
            let render_items = items;
            // Telemetry: time each row built and the transcript's frame.
            let timed = crate::telemetry::enabled();
            let row_probe = self.transcript.probe.clone();
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(
                    v_flex()
                        .size_full()
                        .when(history_loading || history_error.is_some(), |el| {
                            el.child(
                                h_flex()
                                    .flex_none()
                                    .justify_center()
                                    .gap_2()
                                    .py_1p5()
                                    .text_xs()
                                    .text_color(p.dim)
                                    .map(|el| match &history_error {
                                        Some(err) if !history_loading => el
                                            .child(div().text_color(p.danger).truncate().child(
                                                format!("Could not load earlier turns: {err}"),
                                            ))
                                            .child(
                                                kit::button("history-retry")
                                                    .xsmall()
                                                    .ghost()
                                                    .label("Retry")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.retry_older(cx)
                                                    })),
                                            ),
                                        _ => el
                                            .child(kit::spinner("history-loading", 12., p.dim))
                                            .child("Loading earlier turns…"),
                                    }),
                            )
                        })
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .child(
                                    self.smooth_scroll.region(
                                        "transcript",
                                        list(self.transcript.list.clone(), move |ix, _, _| {
                                            let row = render_items.borrow().get(ix).cloned();
                                            match row {
                                                Some(row) => {
                                                    let started = timed.then(crate::util::now_ms);
                                                    rc2.md.begin_row(&row.key);
                                                    let el = render_row(&row, &rc2);
                                                    rc2.md.end_row();
                                                    if let Some(started) = started {
                                                        row_probe
                                                            .borrow_mut()
                                                            .row_built(&row, started);
                                                    }
                                                    el
                                                }
                                                None => div().into_any_element(),
                                            }
                                        })
                                        .size_full()
                                        // Top: start below the fade, so nothing is dimmed at rest.
                                        // Bottom: the composer floats over the list's end, so the
                                        // last message can scroll above it.
                                        .pt(px(TRANSCRIPT_TOP_FADE_H))
                                        .pb(px(composer_h)),
                                    ),
                                )
                                // Telemetry: sample the list after its layout (siblings
                                // prepaint in order). Absent unless export is on.
                                .when(crate::telemetry::enabled(), |el| {
                                    let list = self.transcript.list.clone();
                                    let probe = self.transcript.probe.clone();
                                    let smooth = self.smooth_scroll.clone();
                                    el.child(
                                        canvas(
                                            move |_, _, _| {
                                                sample_transcript(
                                                    &list, &probe, &smooth, composer_h,
                                                )
                                            },
                                            |_, _, _, _| {},
                                        )
                                        .absolute()
                                        .size_0(),
                                    )
                                })
                                // Same layered falloff as the composer halo: each copy
                                // fades from the background to transparent, and stacking
                                // them builds the dense edge. Plain divs have no hitbox,
                                // so the wheel still reaches the list.
                                // On a material there is no background colour to
                                // fade to, so there is no fade.
                                .children(
                                    (0..if self.glass { 0 } else { COMPOSER_HALO_LAYERS }).map(
                                        |_| {
                                            div()
                                                .absolute()
                                                .top_0()
                                                .left_0()
                                                .right_0()
                                                .h(px(TRANSCRIPT_TOP_FADE_H))
                                                .bg(linear_gradient(
                                                    180.,
                                                    linear_color_stop(p.bg, 0.),
                                                    linear_color_stop(p.bg.opacity(0.), 1.),
                                                ))
                                        },
                                    ),
                                )
                                // Over the fade, so nothing covers it.
                                .when_some(find_bar, |el, bar| el.child(bar)),
                        ),
                )
                .into_any_element()
        };

        // The plan lives in the title bar (`session_chrome`).

        // ---- activity dock (desktop `session-activity-bar-dock`): the
        // waiting-messages bubble, then the activity bar. Both use the halo
        // look: a page-coloured fill with a feathered page-coloured glow, or,
        // over a material, the composer's faint pill (`dock_fill`).
        let waiting = !requests.is_empty();
        let glass = self.glass;
        let halo_pill = |el: Stateful<Div>| {
            let el = el
                .flex_none()
                .h(kit::rpx(DOCK_ROW_H))
                .rounded(px(8.))
                .text_color(p.muted);
            let (fill, border) = dock_fill(&p, glass);
            if let Some(border) = border {
                // No page colour to glow with: a faint pill like the composer.
                return el.bg(fill).border_1().border_color(border);
            }
            el.bg(fill).shadow(vec![
                BoxShadow {
                    color: p.bg,
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(4.),
                    inset: false,
                },
                BoxShadow {
                    color: p.bg.opacity(0.85),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(12.),
                    spread_radius: px(4.),
                    inset: false,
                },
                BoxShadow {
                    color: p.bg.opacity(0.5),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(28.),
                    spread_radius: px(9.),
                    inset: false,
                },
            ])
        };
        let activity_bar = (running || waiting).then(|| {
            let tip_cmd = if waiting {
                None
            } else {
                act_full.clone().or_else(|| act_preview.clone())
            };
            let can_cancel = running && !waiting;
            let (dim, mono) = (p.dim, kit::mono_family(cx));
            halo_pill(h_flex().id("activity-bar"))
                .min_w_0()
                .max_w_full()
                .gap_2()
                .px(px(11.))
                .child(if waiting {
                    kit::icon(IconName::MessageCircleQuestionMark, 14., p.accent).into_any_element()
                } else {
                    kit::spinner("activity-spin", 14., p.muted).into_any_element()
                })
                .child(
                    h_flex()
                        .min_w_0()
                        .text_size(kit::rpx(12.5))
                        .font_semibold()
                        .text_color(p.text)
                        .child(div().flex_none().child(if waiting {
                            "Input needed".to_string()
                        } else {
                            act_title.clone()
                        }))
                        .when_some(act_preview.clone().filter(|_| !waiting), |el, pv| {
                            el.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::NORMAL)
                                    .text_color(p.dim)
                                    .child(format!(" · {pv}")),
                            )
                        }),
                )
                .when(waiting, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .text_size(kit::rpx(11.2))
                            .text_color(p.dim)
                            .child("Respond below to continue."),
                    )
                })
                .when(can_cancel || tip_cmd.is_some(), |el| {
                    el.tooltip(move |window, cx| {
                        let cmd = tip_cmd.clone();
                        let mono = mono.clone();
                        Tooltip::element(move |_, _| {
                            v_flex()
                                .max_w(px(512.))
                                .gap_1()
                                .when_some(cmd.clone(), |el, c| {
                                    el.child(div().font_family(mono.clone()).text_xs().child(c))
                                })
                                .when(can_cancel, |el| {
                                    el.child(div().text_color(dim).child("Double Esc to cancel"))
                                })
                        })
                        .build(window, cx)
                    })
                })
        });

        let pending_inputs = view_snapshot.pending_inputs.clone();
        if pending_inputs.is_empty() {
            self.waiting_open = false;
        }
        let waiting_open = self.waiting_open;
        let count = pending_inputs.len();
        let waiting_bubble = (count > 0).then(|| {
            let (text, hover) = (p.text, p.card_hover);
            let hint = format!(
                "{count} waiting {}",
                if count == 1 { "message" } else { "messages" }
            );
            halo_pill(h_flex().id("waiting-bubble"))
                .gap(px(6.4))
                .px(px(9.6))
                .cursor_pointer()
                .when(waiting_open, |el| {
                    el.text_color(text)
                        .bg(if glass { hover } else { p.bg.blend(hover) })
                })
                .hover(move |s| s.text_color(text).bg(hover))
                .tooltip(move |window, cx| kit::wrap_tip(hint.clone()).build(window, cx))
                .child(kit::icon(
                    IconName::Clock,
                    14.,
                    if waiting_open { p.text } else { p.muted },
                ))
                .child(
                    div()
                        .text_size(kit::rpx(12.5))
                        .font_semibold()
                        .text_color(p.text)
                        .child(count.to_string()),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.waiting_open = !this.waiting_open;
                    cx.notify();
                }))
        });
        let can_discard = control && open.can_discard_queued();
        let waiting_panel = (waiting_open && count > 0).then(|| {
            let rows = pending_inputs.iter().map(|input| {
                let queue =
                    Delivery::from_input_state_name(&input.delivery) == Some(Delivery::Queue);
                let mut state = input.state.clone();
                if let Some(first) = state.get_mut(0..1) {
                    first.make_ascii_uppercase();
                }
                let removable = queue && input.state == "queued" && can_discard;
                let id = input.input_id.clone();
                let busy = input.discard_pending;
                h_flex()
                    .min_h(px(32.))
                    .items_start()
                    .gap_2()
                    .pl_2()
                    .pr(px(6.))
                    .py_1()
                    .rounded(px(8.))
                    .bg(p.card)
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_1()
                            .h(px(20.))
                            .text_size(kit::rpx(10.2))
                            .font_semibold()
                            .text_color(p.warn)
                            .child(kit::icon(
                                if queue {
                                    IconName::Plus
                                } else {
                                    IconName::Navigation
                                },
                                12.,
                                p.warn,
                            ))
                            .child(state),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(kit::rpx(11.8))
                            .line_height(kit::rpx(20.))
                            .text_color(p.text)
                            .child(if input.text.is_empty() {
                                format!("{} attachment(s)", input.attachments)
                            } else {
                                input.text.clone()
                            }),
                    )
                    .when(removable, |el| {
                        el.child(
                            div()
                                .id(kit::keyed("waiting-rm", id.clone()))
                                .flex_none()
                                .size(px(24.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(8.))
                                .when(busy, |el| el.opacity(0.45))
                                .when(!busy, |el| {
                                    el.cursor_pointer().hover(move |s| s.bg(p.card_hover))
                                })
                                .tooltip(|window, cx| {
                                    kit::wrap_tip("Remove queued message").build(window, cx)
                                })
                                .child(kit::icon(IconName::X, 13., p.dim))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.discard_queued(&id, cx);
                                })),
                        )
                    })
            });
            v_flex()
                .id("waiting-panel")
                .occlude()
                .w_full()
                .p(px(5.))
                .rounded(px(12.))
                .border_1()
                .border_color(p.border)
                .bg(kit::overlay_fill(&p))
                .when(p.overlay_shadow(), |el| el.shadow_lg())
                .child(
                    v_flex()
                        .id("waiting-list")
                        .max_h(px(256.))
                        .overflow_y_scroll()
                        .gap(px(3.))
                        .children(rows)
                        .map(|el| self.smooth_scroll.region("waiting-list", el)),
                )
        });
        // Desktop `SessionScrollToBottomPill`: pinned to the dock's right end,
        // on the same row (and baseline) as the activity bar and bubbles.
        let scroll_pill = (!at_bottom).then(|| {
            let (hover, text) = (p.card, p.text);
            halo_pill(div().id("scroll-latest"))
                .ml_auto()
                .w(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover).text_color(text))
                .child(gpui_kit::component::Icon::new(IconName::ChevronDown).size(px(16.)))
                .tooltip(|window, cx| {
                    kit::wrap_tip("Scroll to latest message and follow new content")
                        .build(window, cx)
                })
                .on_click(cx.listener(|this, _, _, cx| this.scroll_to_latest(cx)))
        });
        // The dock floats in a slot of constant height above the composer:
        // the measured floating area pads the transcript's end, so a dock that
        // took space when the activity bar or pill appeared moved the content
        // (40px at the pill, 29px at the bar). The slot keeps the last message
        // clear of the dock row; the waiting panel grows upward over the
        // transcript like a popover.
        let dock = div()
            .relative()
            .flex_none()
            .h(kit::rpx(DOCK_ROW_H))
            .debug_selector(|| "dock-row".into())
            .child(
                v_flex()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .gap_2()
                    .children(waiting_panel)
                    .child(
                        h_flex()
                            .px_1()
                            .gap(px(6.4))
                            .min_w_0()
                            .children(waiting_bubble)
                            .children(activity_bar)
                            .children(scroll_pill),
                    ),
            );

        // ---- requests + composer
        let mcp_notice = self.mcp_notice(&p, cx);
        let reconnect_notice = self.reconnect_notice(&view_snapshot, &p, cx);
        let request_cards: Vec<AnyElement> = requests
            .iter()
            .filter_map(|k| {
                self.cards.update(cx, |cards, cx| {
                    cards.request_card(k, false, false, p, window, cx)
                })
            })
            .collect();
        // Requests stack above the composer, growing upward over the
        // transcript. A long one (a big elicitation form) is capped at half the
        // window and scrolls from its top; it takes the wheel itself instead of
        // letting it fall through to the transcript underneath.
        // The cap follows the window: the column above holds its content's
        // height, so a relative max height would have nothing to resolve to.
        // Keyed by the session: another session's cards start at their top.
        let request_cards_id = SharedString::from(format!("request-cards-{key}"));
        let request_cards = (!request_cards.is_empty()).then(|| {
            let list = v_flex()
                .id(request_cards_id.clone())
                .debug_selector(|| "request-cards".into())
                .occlude()
                .w_full()
                .max_h(window.viewport_size().height * REQUEST_CARDS_MAX_FRACTION)
                .overflow_y_scroll()
                .gap_2()
                .children(
                    request_cards
                        .into_iter()
                        .map(|card| div().flex_none().w_full().child(card)),
                );
            self.smooth_scroll
                .region(request_cards_id, list)
                .into_any_element()
        });
        // A read-only session (worktree handed off or archived) shows why
        // instead of a composer (desktop `describeSessionAccess`).
        let read_only = view_snapshot.access.as_ref().map(|a| a.describe());
        let composer = match read_only {
            Some(text) => h_flex()
                .w_full()
                .gap_2()
                .px_4()
                .py_3()
                .rounded(px(14.))
                .bg(kit::overlay_fill(&p))
                .border_1()
                .border_color(p.border)
                .text_sm()
                .text_color(p.muted)
                .child(kit::icon(IconName::Lock, 14., p.muted))
                .child(div().flex_1().min_w_0().child(text)),
            None => self.session_composer(&view_snapshot, control, &p, window, cx),
        };
        // A soft halo in the page background color around the composer: text
        // scrolling under it dissolves instead of meeting a hard edge.
        let halo = vec![
            BoxShadow {
                color: if self.glass { p.bg.opacity(0.) } else { p.bg },
                offset: point(px(0.), px(0.)),
                blur_radius: px(COMPOSER_HALO_BLUR),
                spread_radius: px(COMPOSER_HALO_SPREAD),
                inset: false
            };
            COMPOSER_HALO_LAYERS
        ];
        let composer = if read_only.is_some() {
            div().id("session-read-only").child(composer).shadow(halo)
        } else {
            super::start::drop_zone("session-drop", composer, &p, cx).shadow(halo)
        };
        // Measure the floating area; re-render once when its height changes.
        let measure = {
            let (cell, weak) = (self.transcript.composer_h.clone(), cx.entity().downgrade());
            canvas(
                move |bounds, window, _| {
                    let h = f32::from(bounds.size.height);
                    if (cell.get() - h).abs() > 0.5 {
                        cell.set(h);
                        window.on_next_frame(move |_, cx| {
                            let _ = weak.update(cx, |_, cx| cx.notify());
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };
        // Floats over the transcript's end. The fade runs from transparent at
        // the top to the page background behind the composer; plain divs
        // have no hitbox, so the wheel over the fade still reaches the list.
        let bottom = div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .justify_center()
            .px(px(self.density.row_pad()))
            .pb_4()
            .pt(px(COMPOSER_FADE_H))
            // Fades in over the top strip, then stays a partial veil so text
            // that scrolled past is still faintly visible beside and below.
            .bg(linear_gradient(
                180.,
                linear_color_stop(p.bg.opacity(0.), 0.),
                linear_color_stop(
                    p.bg.opacity(if self.glass { 0. } else { COMPOSER_VEIL }),
                    0.35,
                ),
            ))
            .child(measure)
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(self.density.column_max()))
                    .gap_2()
                    .children(mcp_notice)
                    .children(request_cards)
                    .child(dock)
                    .children(reconnect_notice)
                    .child(self.smooth_scroll.region("composer", composer)),
            );

        let chat = v_flex()
            .size_full()
            .when(self.density.is_compact(), |el| {
                el.font_family(kit::SYSTEM_UI)
            })
            .when_some(error.filter(|_| !empty), |el, err| {
                el.child(
                    h_flex()
                        .flex_none()
                        .mx(px(self.density.row_pad()))
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .rounded(px(8.))
                        .bg(p.danger.opacity(0.1))
                        .text_xs()
                        .text_color(p.danger)
                        .child(kit::icon(IconName::CircleAlert, 13., p.danger))
                        .child(div().flex_1().child(err)),
                )
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(transcript)
                    .child(bottom),
            )
            .into_any_element();
        self.with_turn_diff(chat, window, cx)
    }
}

/// What the notice above the composer says about a detached remote session
/// (`None` while it is attached). Names the node, never "Error".
fn detached_notice_text(link: &crate::session::RemoteLink) -> Option<String> {
    let detached = link.detached.as_ref()?;
    let node = link.node_name();
    Some(if detached.still_unreachable {
        format!("{node} is still unreachable.")
    } else {
        format!("{node} is unreachable \u{2014} showing the last saved copy.")
    })
}

impl Render for SessionPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_session(window, cx)
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: the gpui glob brings a `test` macro that shadows `#[test]`.
    use super::{fenced, reasoning_title, work_blocks};
    use super::{
        humanize_tool_name, is_read, is_shell, link_ranges, tool_label, workspace_relative,
    };
    use crate::session::{Thought, WorkEntry};

    #[test]
    fn fences_outrun_backticks_in_the_code() {
        assert_eq!(fenced("yaml", "a: 1"), "```yaml\na: 1\n```");
        assert_eq!(
            fenced("yaml", "cmd: \"````x````\""),
            "`````yaml\ncmd: \"````x````\"\n`````"
        );
    }

    // Exercise the list operations used by expansion and transcript sync.
    #[gpui_kit::test]
    fn expansion_preserves_scroll_anchor_and_streaming_still_follows(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{
            AppContext as _, Context, FollowMode, IntoElement as _, ListAlignment, ListOffset,
            ListState, Render, Styled as _, Window, div, list, point, px, size,
        };
        use std::{cell::Cell, rc::Rc};
        struct Fixture {
            state: ListState,
            expanded: Rc<Cell<bool>>,
        }
        impl Render for Fixture {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut Context<Self>,
            ) -> impl gpui_kit::IntoElement {
                let expanded = self.expanded.clone();
                list(self.state.clone(), move |ix, _, _| {
                    let height = if ix == 1 {
                        if expanded.get() { 2400. } else { 2000. }
                    } else {
                        100.
                    };
                    div().h(px(height)).w_full().into_any_element()
                })
                .size_full()
            }
        }
        let cx = cx.add_empty_window();
        let state = ListState::new(5, ListAlignment::Top, px(1200.));
        let expanded = Rc::new(Cell::new(false));
        let draw = |cx: &mut gpui_kit::VisualTestContext| {
            cx.draw(point(px(0.), px(0.)), size(px(600.), px(500.)), |_, cx| {
                cx.new(|_| Fixture {
                    state: state.clone(),
                    expanded: expanded.clone(),
                })
                .into_any_element()
            });
        };
        state.set_follow_mode(FollowMode::Tail);
        draw(cx);
        state.scroll_to(ListOffset {
            item_ix: 1,
            offset_in_item: px(900.),
        });
        draw(cx);
        let before = state.logical_scroll_top();
        state.pause_following_tail();
        expanded.set(true);
        state.remeasure_items(1..2);
        draw(cx);
        assert_eq!(before.offset_in_item, px(900.));
        assert_eq!(state.logical_scroll_top(), before);
        assert!(!state.is_following_tail());

        state.scroll_to(ListOffset {
            item_ix: 0,
            offset_in_item: px(25.),
        });
        draw(cx);
        let before = state.logical_scroll_top();
        state.pause_following_tail();
        expanded.set(false);
        state.remeasure_items(1..2);
        draw(cx);
        assert_eq!(state.logical_scroll_top(), before);

        state.set_follow_mode(FollowMode::Tail);
        state.scroll_to_end();
        draw(cx);
        let before = state.logical_scroll_top();
        state.pause_following_tail();
        expanded.set(true);
        state.remeasure_items(1..2);
        draw(cx);
        assert_eq!(state.logical_scroll_top(), before);
        assert!(!state.is_following_tail());

        // Re-enable follow, as the jump-to-bottom control does. Streaming
        // changes must still follow the end without a user disclosure click.
        expanded.set(false);
        state.remeasure_items(1..2);
        state.set_follow_mode(FollowMode::Tail);
        state.scroll_to_end();
        draw(cx);
        let before = state.logical_scroll_top();
        expanded.set(true);
        state.remeasure_items(1..2);
        draw(cx);
        assert!(state.is_following_tail());
        assert_eq!(
            state.logical_scroll_top().offset_in_item - before.offset_in_item,
            px(400.)
        );
    }

    /// Spec "Scrolling past a diagram": a diagram row's height is known when
    /// the list first builds it, so scrolling up past it leaves the anchor
    /// where it is and later frames do not move it.
    #[gpui_kit::test]
    fn scrolling_past_a_diagram_does_not_jump(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{
            AppContext as _, Context, IntoElement as _, ListAlignment, ListOffset, ListState,
            ParentElement as _, Render, Styled as _, Window, div, list, point, px, size,
        };
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        // Wide enough to be scaled down and tall enough to matter.
        let mut diagram = String::from("```mermaid\nflowchart LR\n");
        for i in 0..12 {
            diagram.push_str(&format!(
                "  node{i}[Step number {i}] --> node{}[Step {}]\n",
                i + 1,
                i + 1
            ));
            diagram.push_str(&format!("  node{i} --> branch{i}[Branch {i}]\n"));
        }
        diagram.push_str("```");
        struct Fixture {
            state: ListState,
            kept: super::super::md::Kept,
            diagram: String,
        }
        impl Render for Fixture {
            fn render(
                &mut self,
                _: &mut Window,
                cx: &mut Context<Self>,
            ) -> impl gpui_kit::IntoElement {
                let p = *crate::theme::palette(cx);
                let (kept, diagram) = (self.kept.clone(), self.diagram.clone());
                list(self.state.clone(), move |ix, _, _| {
                    let key = format!("row-{ix}");
                    kept.begin_row(&key);
                    let row = match ix {
                        1 => div()
                            .w_full()
                            .child(kept.markdown(key, diagram.clone(), &p))
                            .into_any_element(),
                        _ => div().h(px(120.)).w_full().into_any_element(),
                    };
                    kept.end_row();
                    row
                })
                .size_full()
            }
        }
        let cx = cx.add_empty_window();
        let state = ListState::new(6, ListAlignment::Top, px(1200.));
        let kept = super::super::md::Kept::default();
        let draw = |cx: &mut gpui_kit::VisualTestContext| {
            cx.run_until_parked();
            cx.draw(point(px(0.), px(0.)), size(px(600.), px(500.)), |_, cx| {
                cx.new(|_| Fixture {
                    state: state.clone(),
                    kept: kept.clone(),
                    diagram: diagram.clone(),
                })
                .into_any_element()
            });
        };
        // Start below the diagram, then scroll up past it.
        state.scroll_to(ListOffset {
            item_ix: 3,
            offset_in_item: px(0.),
        });
        draw(cx);
        for _ in 0..6 {
            state.scroll_by(px(-60.));
            draw(cx);
        }
        let top = state.logical_scroll_top();
        let rows: Vec<_> = (0..6).map(|ix| state.bounds_for_item(ix)).collect();
        let height = rows[1].expect("diagram row was built").size.height;
        assert!(
            height > px(60.),
            "the diagram has its own height: {height:?}"
        );
        // Later frames and a remeasure of the diagram row change nothing.
        for _ in 0..3 {
            state.remeasure_items(1..2);
            draw(cx);
        }
        assert_eq!(state.logical_scroll_top(), top);
        let after: Vec<_> = (0..6).map(|ix| state.bounds_for_item(ix)).collect();
        assert_eq!(after, rows);
    }

    fn thought(id: &str, part: Option<&str>) -> WorkEntry {
        WorkEntry::Thought(Thought {
            id: id.into(),
            part: part.map(Into::into),
            text: format!("**{id}**"),
        })
    }

    #[test]
    fn summary_runs_group_into_one_block() {
        let entries = [
            thought("a", Some("rs:summary:0")),
            thought("b", Some("rs:summary:1")),
            thought("raw", None),
            thought("c", Some("rs:summary:2")),
        ];
        let sizes: Vec<usize> = work_blocks(&entries).iter().map(|b| b.len()).collect();
        // Raw reasoning breaks a run and is never joined.
        assert_eq!(sizes, [2, 1, 1]);
    }

    #[test]
    fn reasoning_title_is_plain_and_clipped() {
        assert_eq!(
            reasoning_title("**Checking scope filters**"),
            "Checking scope filters"
        );
        let long = "word ".repeat(60);
        let title = reasoning_title(&long);
        assert_eq!(title.chars().count(), 122);
        assert!(title.ends_with("..."));
    }

    #[test]
    fn link_ranges_find_urls_without_markup() {
        let text = "see [llms.txt](https://a.com/llms.txt). Or <http://b.org/x?y=1>, \
                    \"https://c.io/p\" and https://d.dev/page.";
        let found: Vec<&str> = link_ranges(text).into_iter().map(|r| &text[r]).collect();
        assert_eq!(
            found,
            [
                "https://a.com/llms.txt",
                "http://b.org/x?y=1",
                "https://c.io/p",
                "https://d.dev/page"
            ]
        );
        assert!(link_ranges("https:// nothing, xhttps://glued.com").is_empty());
    }

    use crate::session::ToolCall;

    fn call(title: &str, kind: &str) -> ToolCall {
        let mut call = ToolCall::new("t");
        call.title = title.into();
        call.kind = kind.into();
        call.status = "completed".into();
        call
    }

    #[test]
    fn delegate_brief_keeps_objective_and_hides_the_rest() {
        let mut c = call("delegate", "other");
        c.input = Some(serde_json::json!({
            "target_agent_id": "cedar",
            "objective": " Cross-examine willow ",
            "context": "evidence",
            "constraints": "",
            "expected_output": "report",
        }));
        let brief = super::DelegateBrief::parse(&c).expect("delegate");
        assert_eq!(brief.target.as_deref(), Some("cedar"));
        assert_eq!(brief.objective, "Cross-examine willow");
        // The expected output is shown with the objective, not behind the
        // disclosure.
        assert_eq!(brief.expected_output.as_deref(), Some("report"));
        let labels: Vec<&str> = brief.details.iter().map(|(l, _)| l.as_str()).collect();
        assert!(labels.contains(&"Context") && !labels.contains(&"Expected output"));
        assert!(!labels.contains(&"Constraints"), "empty fields are dropped");
        assert_eq!(tool_label(&c), "Delegate");
        assert_eq!(super::tool_preview_raw(&c), "Cross-examine willow");
        assert!(super::DelegateBrief::parse(&call("shell", "execute")).is_none());
    }

    // A tool without a card of its own names its arguments in its row, never
    // the first line of its result.
    #[test]
    fn generic_row_names_an_argument_not_the_result() {
        let mut c = call("mcp_tickets_find", "other");
        c.input = Some(serde_json::json!({"max": 5, "text": "printer jams", "open": true}));
        c.set_output("T-1042\topen\tPrinter jams on duplex".into());
        assert_eq!(super::tool_preview_raw(&c), "printer jams");
        c.input = Some(serde_json::json!({"max": 5, "open": true}));
        assert_eq!(super::tool_preview_raw(&c), "max: 5 · open: true");
        // Without arguments it names nothing, still not the result.
        c.input = None;
        assert_eq!(super::tool_preview_raw(&c), "");
    }

    #[test]
    fn paths_relative_to_workspace_only() {
        let ws = "/p/app";
        assert_eq!(workspace_relative("/p/app/src/a.rs", ws), "src/a.rs");
        assert_eq!(
            workspace_relative("cd /p/app && grep x /p/app/src", ws),
            "cd . && grep x src"
        );
        assert_eq!(
            workspace_relative("/p/app2/x /etc/hosts", ws),
            "/p/app2/x /etc/hosts"
        );
        assert_eq!(workspace_relative("/q/p/app/x", ws), "/q/p/app/x");
        assert_eq!(workspace_relative("/p/app/", ws), ".");
    }

    #[test]
    fn labels_match_desktop() {
        assert_eq!(tool_label(&call("read_tool", "other")), "Read file");
        assert_eq!(tool_label(&call("Run shell", "execute")), "Shell");
        assert_eq!(tool_label(&call("multiedit", "edit")), "Edit");
        assert_eq!(tool_label(&call("search_text", "search")), "Search");
        assert_eq!(tool_label(&call("get_function", "other")), "Read function");
        assert_eq!(tool_label(&call("mcp_Shell", "other")), "Shell");
        assert_eq!(humanize_tool_name("run my_tool.name"), "My tool name");
        assert_eq!(humanize_tool_name(""), "Tool call");
    }

    const SKILL_OUTPUT: &str = "<skill_content name=\"rust-skills\">\n\
        <description>Rust guidelines & examples</description>\n\
        <base_path>file:///skills/rust-skills</base_path>\n\
        <content>\n# Rust\n\n```xml\n<content>example</content>\n```\n\n    indented\n</content>\n\
        <sample_files>\n  - references (dir)\n  - SKILL.md (file)\n</sample_files>\n\
        </skill_content>";

    #[test]
    fn skill_result_separates_metadata_from_markdown() {
        let skill = super::SkillContent::parse(SKILL_OUTPUT).expect("valid skill output");
        assert!(!skill.incomplete);
        assert_eq!(skill.name, "rust-skills");
        assert_eq!(skill.description, "Rust guidelines & examples");
        assert_eq!(skill.base_path, "/skills/rust-skills");
        assert_eq!(
            skill.content,
            "# Rust\n\n```xml\n<content>example</content>\n```\n\n    indented"
        );
        assert_eq!(
            skill.sample_files,
            Some("  - references (dir)\n  - SKILL.md (file)")
        );
        // Sample files are optional; neither they nor the outer tags enter the markdown.
        let no_files = SKILL_OUTPUT.replace(
            "<sample_files>\n  - references (dir)\n  - SKILL.md (file)\n</sample_files>\n",
            "",
        );
        let parsed = super::SkillContent::parse(&no_files).expect("skill without files");
        assert_eq!(parsed.sample_files, None);
        assert_eq!(parsed.content, skill.content);
    }

    #[test]
    fn history_clipped_skill_body_still_uses_the_skill_card() {
        // The Rust skill exceeds history's 32 KiB result limit. Reproduce the
        // same byte-prefix clipping (including UTF-8 and markup in examples).
        let header = "<skill_content name=\"rust-skills\">\n\
            <description>Rust guidelines</description>\n\
            <base_path>file:///skills/rust-skills</base_path>\n<content>\n";
        let body = "# Rust\n\n```xml\n<content>example</content>\n```\n".to_string()
            + &"- Ownership and borrowing: 日本語\n".repeat(1400);
        let output = format!("{header}{body}\n</content>\n</skill_content>");
        let mut end = 32 * 1024;
        while !output.is_char_boundary(end) {
            end -= 1;
        }
        let clipped = &output[..end];
        let skill = super::SkillContent::parse(clipped).expect("metadata survives clipping");
        assert!(skill.incomplete);
        assert_eq!(skill.name, "rust-skills");
        assert_eq!(skill.description, "Rust guidelines");
        assert_eq!(skill.base_path, "/skills/rust-skills");
        assert_eq!(
            skill.content,
            clipped[header.len()..].trim_end_matches(['\r', '\n'])
        );
        assert!(skill.content.contains("<content>example</content>"));
        assert!(skill.sample_files.is_none());
        let mut tool = call("skill", "other");
        tool.set_output(clipped.into());
        assert!(super::has_own_card(&tool));
        assert_eq!(super::tool_preview_raw(&tool), "rust-skills");
        tool.status = "failed".into();
        assert!(!super::has_own_card(&tool));
    }

    #[test]
    fn skill_metadata_must_be_intact_before_rendering_a_partial_body() {
        for tag in ["<description>", "<base_path>", "<content>"] {
            let end = SKILL_OUTPUT.find(tag).expect("fixture tag") + tag.len() - 1;
            assert!(super::SkillContent::parse(&SKILL_OUTPUT[..end]).is_none());
        }
    }

    #[test]
    fn malformed_and_failed_skill_results_keep_the_raw_view() {
        for output in [
            "",
            "Permission denied",
            "<skill_content name=\"rust-skills\">",
            "<skill_content name=\"x\"><content>missing metadata</content></skill_content>",
        ] {
            assert!(super::SkillContent::parse(output).is_none());
        }
        let mut skill_call = call("skill", "other");
        skill_call.set_output(SKILL_OUTPUT.into());
        assert_eq!(super::tool_preview_raw(&skill_call), "rust-skills");
        assert!(super::has_own_card(&skill_call));
        skill_call.status = "failed".into();
        assert!(!super::has_own_card(&skill_call));
        skill_call.status = "completed".into();
        skill_call.set_output("legacy unwrapped skill instructions".into());
        assert!(!super::has_own_card(&skill_call));
        // A non-skill tool returning similar markup must retain its own renderer.
        let mut other = call("custom_tool", "other");
        other.set_output(SKILL_OUTPUT.into());
        assert!(!super::has_own_card(&other));
    }

    #[test]
    fn picks_attached_views() {
        assert!(is_read(&call("read_tool", "other")));
        assert!(is_read(&call("get_symbol", "other")));
        assert!(!is_read(&call("index", "other")));
        assert!(is_shell(&call("shell", "execute")));
        assert!(!is_shell(&call("read_tool", "other")));
    }
}

/// Frame cost of a transcript with one very large work group (run with
/// `cargo test --release -- --ignored --nocapture transcript_frame_cost`).
#[cfg(test)]
mod perf {
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;

    use super::super::session_pane::open_pane_for_test;
    use crate::session::SessionView;

    /// A running turn of `calls` shell calls with realistic JSON results.
    pub(super) fn big_session(calls: usize) -> SessionView {
        let mut view = SessionView::new("test-agent", "s", "/w", "big");
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": { "type": "text", "text": "watch the repo" } }),
        );
        let stdout = format!(
            "## main...origin/main\n{}\n 12 files changed, 340 insertions(+), 120 deletions(-)",
            (0..40)
                .map(|i| format!(" M src/module_{i}/file_{i}.rs"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let output = json!({ "stdout": stdout, "stderr": "", "exit_code": 0 }).to_string();
        for i in 0..calls {
            view.apply(&json!({ "sessionUpdate": "tool_call", "toolCallId": format!("t{i}"),
                "title": "Run shell", "kind": "execute", "status": "completed",
                "rawInput": { "command": "git --no-optional-locks status --short --branch; git diff --name-status; git diff --cached --shortstat" },
                "content": [{ "type": "content", "content": { "type": "text", "text": output } }] }));
        }
        view.phase = "running".into();
        view
    }

    #[gpui_kit::test]
    #[ignore = "timing measurement, run by hand"]
    fn transcript_frame_cost(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let (handle, app) = open_pane_for_test(
            cx,
            crate::store::automations::schedule_ui_fixture(),
            big_session(1600),
        );
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, _| {
                // Expand the work group ("+N previous work entries").
                app.expanded.insert("tool-t0".into());
            });
            for _ in 0..3 {
                window.refresh();
                window.render_frame(cx);
            }
            let frames = 60;
            let started = std::time::Instant::now();
            for _ in 0..frames {
                app.update(cx, |app, _| {
                    app.transcript.list.scroll_by(gpui_kit::px(-40.))
                });
                window.refresh();
                window.render_frame(cx);
            }
            // The group really is one row per call, and the frames scrolled through them.
            assert!(app.read(cx).transcript.list.item_count() > 1600);
            let per_frame = started.elapsed().as_secs_f64() * 1000. / f64::from(frames);
            eprintln!("transcript_frame_cost: {per_frame:.1} ms/frame (1600 calls, expanded)");
        })
        .unwrap();
    }
}

#[cfg(test)]
mod compact_tests {
    use gpui_kit::AppContext as _;
    use gpui_kit::test::TestWindowExt as _;

    use super::super::session_pane::{SessionPane, open_pane_with_density_for_test};
    use super::Density;
    use super::perf::big_session;
    use gpui_kit::ParentElement as _;

    fn pane(
        cx: &mut gpui_kit::TestAppContext,
        calls: usize,
        density: Density,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<SessionPane>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let (handle, pane) = open_pane_with_density_for_test(
            cx,
            crate::store::automations::schedule_ui_fixture(),
            big_session(calls),
            density,
        );
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        (handle, pane)
    }

    fn set_rem(cx: &mut gpui_kit::TestAppContext, handle: gpui_kit::AnyWindowHandle, rem: f32) {
        use gpui_kit::test::TestWindowExt as _;
        // The zoom control: Root sets every window's rem from the theme's
        // base font size each frame.
        cx.update(|cx| gpui_kit::component::Theme::update(cx, |t| t.font_size = gpui_kit::px(rem)));
        cx.update_window(handle, |_, window, cx| {
            window.refresh();
            window.render_frame(cx);
        })
        .unwrap();
    }

    // appearance / Font size: text-paired heights follow the rem size
    #[gpui_kit::test]
    fn the_dock_row_grows_with_the_rem_size(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = pane(cx, 1, Density::Comfortable);
        // The default, and the interface size's range with sizes between.
        for rem in [16., 10., 12., 20., 24., 32.] {
            set_rem(cx, handle, rem);
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            let dock = vcx.debug_bounds("dock-row").expect("the dock row");
            assert_eq!(
                f32::from(dock.size.height),
                super::DOCK_ROW_H * rem / 16.,
                "rem {rem}"
            );
        }
    }

    // appearance / Font size: tool output lines keep the code size's line
    // box whatever the interface size; only the padding follows the rem
    #[gpui_kit::test]
    fn tool_output_padding_follows_the_rem_size(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{AvailableSpace, InteractiveElement as _, point, px, size};
        let p = crate::theme::Palette::dark();
        let mono: gpui_kit::SharedString = "IBM Plex Mono".into();
        let vcx = cx.add_empty_window();
        let mut heights = Vec::new();
        for rem in [16., 12., 20., 24.] {
            vcx.update(|window, _| window.set_rem_size(px(rem)));
            vcx.draw(
                point(px(0.), px(0.)),
                size(
                    AvailableSpace::Definite(px(400.)),
                    AvailableSpace::Definite(px(600.)),
                ),
                |_, _| {
                    super::flat_frame(&p, &mono, 1.)
                        .child("a\nb\nc")
                        .debug_selector(|| "tool-lines".into())
                },
            );
            let block = vcx.debug_bounds("tool-lines").expect("the block");
            heights.push(f32::from(block.size.height));
        }
        // Three lines of TOOL_LINE_H (the code size's, absolute) and the
        // block's py_2 (rem-based padding, 1 rem in all).
        assert_eq!(heights[0], 3. * super::TOOL_LINE_H + 16.);
        for (rem, h) in [16., 12., 20., 24.].into_iter().zip(&heights) {
            assert_eq!(*h, 3. * super::TOOL_LINE_H + rem, "rem {rem}");
        }
    }

    // appearance / Code size: code text and its line box follow the code
    // size, absolute (not the rem size); the default is exactly the old
    // layout.
    #[gpui_kit::test]
    fn tool_output_lines_grow_with_the_code_size(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{AvailableSpace, InteractiveElement as _, point, px, size};
        let p = crate::theme::Palette::dark();
        let mono: gpui_kit::SharedString = "IBM Plex Mono".into();
        let vcx = cx.add_empty_window();
        let mut at = |rem: f32, scale: f32| {
            vcx.update(|window, _| window.set_rem_size(px(rem)));
            vcx.draw(
                point(px(0.), px(0.)),
                size(
                    AvailableSpace::Definite(px(400.)),
                    AvailableSpace::Definite(px(600.)),
                ),
                |_, _| {
                    super::flat_frame(&p, &mono, scale)
                        .child("a\nb\nc")
                        .debug_selector(|| "tool-lines".into())
                },
            );
            f32::from(
                vcx.debug_bounds("tool-lines")
                    .expect("the block")
                    .size
                    .height,
            )
        };
        // Padding is the interface's (rem); the three lines are the code's.
        // Layout snaps to the device's pixels: within one of them.
        let near = |got: f32, want: f32, what: &str| {
            assert!((got - want).abs() <= 1., "{what}: {got} for {want}");
        };
        let default = at(16., 1.);
        assert_eq!(default, 3. * super::TOOL_LINE_H + 16.);
        near(
            at(16., 20. / 13.),
            3. * super::TOOL_LINE_H * 20. / 13. + 16.,
            "20 px",
        );
        near(
            at(16., 8. / 13.),
            3. * super::TOOL_LINE_H * 8. / 13. + 16.,
            "8 px",
        );
        // The code size is absolute: a larger interface only grows the
        // padding ("Code size 14" at interface 20 is still 14 px code).
        near(
            at(24., 2.),
            3. * super::TOOL_LINE_H * 2. + 16. * 24. / 16.,
            "rem 24, scale 2",
        );
        near(
            at(20., 14. / 13.),
            3. * super::TOOL_LINE_H * 14. / 13. + 20.,
            "rem 20, 14 px",
        );
    }

    // appearance / Code size: rows depend on the code size, so it is in the
    // key that decides when they are measured again.
    #[gpui_kit::test]
    fn the_code_size_is_part_of_the_row_key(cx: &mut gpui_kit::TestAppContext) {
        use std::hash::{DefaultHasher, Hasher as _};
        let (_, mut rc) = agent_reply(cx, Density::Comfortable);
        let mut key = |scale: f32| {
            rc.mono_scale = scale;
            let mut h = DefaultHasher::new();
            rc.hash_globals(&mut h);
            h.finish()
        };
        let default = key(1.);
        assert_eq!(default, key(1.));
        assert_ne!(default, key(14. / 13.));
        assert_ne!(key(14. / 13.), key(16. / 13.));
    }

    // appearance / Interface font: prose wraps per family, so the family
    // alone changes the row key.
    #[gpui_kit::test]
    fn the_interface_family_is_part_of_the_row_key(cx: &mut gpui_kit::TestAppContext) {
        use std::hash::{DefaultHasher, Hasher as _};
        let (_, mut rc) = agent_reply(cx, Density::Comfortable);
        let mut key = |family: &str| {
            rc.sans = family.to_string().into();
            let mut h = DefaultHasher::new();
            rc.hash_globals(&mut h);
            h.finish()
        };
        let default = key("Inter");
        assert_eq!(default, key("Inter"));
        assert_ne!(default, key("IBM Plex Sans"));
    }

    fn expand(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        pane: &gpui_kit::Entity<SessionPane>,
        key: &str,
    ) {
        cx.update_window(handle, |_, window, cx| {
            pane.update(cx, |pane, cx| {
                pane.expanded.insert(key.into());
                cx.notify();
            });
            window.render_frame(cx);
        })
        .unwrap();
    }

    // quick-panel / Tool call in the panel
    #[gpui_kit::test]
    fn compact_tool_call_is_one_row_until_expanded(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = pane(cx, 1, Density::Compact);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let row = vcx.debug_bounds("tool-row-t0").expect("the tool row shows");
        assert!(
            f32::from(row.size.height) <= 32.,
            "one line, got {:?}",
            row.size.height
        );
        assert!(
            vcx.debug_bounds("tool-card-t0").is_none(),
            "no output card while collapsed"
        );
        drop(vcx);

        expand(cx, handle, &pane, "t0");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("tool-card-t0").is_some(),
            "expands inline when asked"
        );
    }

    /// The fill a `Div` was given, if any.
    fn fill_of(mut el: gpui_kit::Div) -> Option<gpui_kit::Fill> {
        use gpui_kit::Styled as _;
        el.style().background.clone()
    }

    fn glass_palette() -> crate::theme::Palette {
        crate::quick::hud::hud_palette(&crate::theme::Palette::dark(), true)
    }

    // quick-panel / Expanded shell output over glass
    #[gpui_kit::test]
    fn expanded_shell_output_over_glass(cx: &mut gpui_kit::TestAppContext) {
        let p = glass_palette();
        let mono: gpui_kit::SharedString = "IBM Plex Mono".into();
        // Only the card's frame fills; the blocks inside it do not.
        assert!(fill_of(super::flat_frame(&p, &mono, 1.)).is_none());
        assert!(fill_of(super::flat_note("note", &p)).is_none());
        assert!(fill_of(super::flat_frame(&p, &mono, 1.).child("a")).is_none());
        assert!(fill_of(super::tool_card_frame(&p)).is_some());

        let (handle, pane) = pane(cx, 1, Density::Compact);
        cx.update_window(handle, |_, _, cx| {
            pane.update(cx, |pane, cx| {
                pane.set_palette(Some(glass_palette()), cx);
                pane.set_glass(true, cx);
            });
        })
        .unwrap();
        expand(cx, handle, &pane, "t0");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tool-card-t0").is_some());
    }

    // quick-panel / Expanded file read and fetch over glass
    #[gpui_kit::test]
    fn expanded_file_read_and_fetch_over_glass() {
        let p = glass_palette();
        // `read_output(.., flat = true, ..)` draws its code cards with this fill.
        assert!(super::super::code::card_fill(&p, true).is_none());
        assert_eq!(super::super::code::card_fill(&p, false), Some(p.bg));
    }

    // quick-panel / Expanded edit over glass
    #[gpui_kit::test]
    fn expanded_edit_over_glass(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::Styled as _;
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
            let p = glass_palette();
            let mut call = crate::session::ToolCall::default();
            call.stats = (1, 1);
            call.diffs = vec![crate::session::Diff {
                path: "a.txt".into(),
                old: Some("a\nb\n".into()),
                new: "a\nc\n".into(),
                old_start: None,
                new_start: None,
                snippet: true,
            }];
            let patch = crate::session::patch::TurnPatch::build("", [&call]);
            let view = super::super::diff_view::DiffView::new(
                &patch,
                vec![],
                crate::store::DiffLayout::Unified,
                "",
                cx,
            );
            assert_eq!((view.added, view.removed, view.sections), (1, 1, 1));
            // One fill per card: the viewer paints none over the card's.
            let mut card = view.element(&p, "Mono".into(), gpui_kit::px(12.), true, false);
            assert_eq!(
                card.style().background,
                Some(gpui_kit::transparent_black().into())
            );
        });
    }

    // quick-panel / Expanded tool details without a material
    #[gpui_kit::test]
    fn expanded_tool_details_without_a_material() {
        for p in [
            crate::theme::Palette::dark(),
            crate::theme::Palette::light(),
        ] {
            assert_eq!(
                fill_of(super::tool_card_frame(&p)),
                Some(gpui_kit::Fill::from(p.bg))
            );
        }
    }

    // quick-panel / Running tool over glass
    #[gpui_kit::test]
    fn running_tool_over_glass() {
        let p = glass_palette();
        let (fill, border) = super::dock_fill(&p, true);
        assert!(fill.a < 0.2, "translucent, got {}", fill.a);
        assert_eq!(fill, p.chip, "the composer's fill");
        assert_eq!(border, Some(p.border));
    }

    // quick-panel / Waiting messages and scroll button over glass
    #[gpui_kit::test]
    fn waiting_messages_and_scroll_button_over_glass() {
        // The three pills share one helper.
        for user in [
            crate::theme::Palette::dark(),
            crate::theme::Palette::light(),
        ] {
            let p = crate::quick::hud::hud_palette(&user, true);
            let (fill, _) = super::dock_fill(&p, true);
            assert!(fill.a < 0.2);
            assert_eq!(fill, p.chip);
        }
    }

    // quick-panel / Activity row without a material
    #[gpui_kit::test]
    fn activity_row_without_a_material() {
        for p in [
            crate::theme::Palette::dark(),
            crate::theme::Palette::light(),
            crate::quick::hud::hud_palette(&crate::theme::Palette::dark(), false),
        ] {
            assert_eq!(super::dock_fill(&p, false), (p.bg, None));
        }
    }

    #[gpui_kit::test]
    fn compact_running_group_folds_to_its_last_block(cx: &mut gpui_kit::TestAppContext) {
        // Comfortable shows up to three calls of a running turn whole.
        let (handle, _pane) = pane(cx, 3, Density::Comfortable);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        for id in ["tool-row-t0", "tool-row-t1", "tool-row-t2"] {
            assert!(vcx.debug_bounds(id).is_some(), "{id} in a comfortable pane");
        }
        drop(vcx);

        // Compact keeps only the last one behind "+N previous work entries".
        let (handle, _pane) = pane(cx, 3, Density::Compact);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tool-row-t0").is_none());
        assert!(vcx.debug_bounds("tool-row-t1").is_none());
        assert!(vcx.debug_bounds("tool-row-t2").is_some());
    }

    #[gpui_kit::test]
    fn compact_composer_has_no_options_panel(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _main) = pane(cx, 1, Density::Comfortable);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("composer-options").is_some(),
            "main window options"
        );
        let comfortable_h = vcx
            .debug_bounds("composer-input")
            .expect("input")
            .size
            .height;
        drop(vcx);
        let (handle, _pane) = pane(cx, 1, Density::Compact);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("composer-options").is_none());
        let compact_h = vcx
            .debug_bounds("composer-input")
            .expect("input")
            .size
            .height;
        assert!(
            compact_h < comfortable_h,
            "{compact_h:?} vs {comfortable_h:?}"
        );
    }

    /// `big_session` where the agent offers Build, Plan and Review.
    fn with_modes(current: &str) -> crate::session::SessionView {
        let mut view = big_session(1);
        view.apply_modes(Some(&serde_json::json!({
            "currentModeId": current,
            "availableModes": [
                { "id": "build", "name": "Build" },
                { "id": "plan", "name": "Plan" },
                { "id": "review", "name": "Review" },
            ],
        })));
        view
    }

    fn pane_of(
        cx: &mut gpui_kit::TestAppContext,
        view: crate::session::SessionView,
        density: Density,
    ) -> gpui_kit::AnyWindowHandle {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let (handle, _pane) = open_pane_with_density_for_test(
            cx,
            crate::store::automations::schedule_ui_fixture(),
            view,
            density,
        );
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        handle
    }

    // quick-panel / Mode in a conversation
    #[gpui_kit::test]
    fn compact_composer_shows_the_mode(cx: &mut gpui_kit::TestAppContext) {
        let handle = pane_of(cx, with_modes("plan"), Density::Compact);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let chip = vcx
            .debug_bounds("composer-mode")
            .expect("a mode chip is shown");
        assert!(
            vcx.debug_bounds("composer-mode:Plan").is_some(),
            "named Plan"
        );
        // The send button follows it, with no model chip between (design D20).
        let send = vcx.debug_bounds("composer-send").expect("the send button");
        assert!(chip.right() <= send.left(), "{chip:?} vs {send:?}");
        drop(vcx);

        // The comfortable composer has the Options control instead.
        let handle = pane_of(cx, with_modes("plan"), Density::Comfortable);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("composer-mode:Plan").is_none());
    }

    #[gpui_kit::test]
    fn no_mode_chip_when_the_agent_offers_no_modes(cx: &mut gpui_kit::TestAppContext) {
        let handle = pane_of(cx, big_session(1), Density::Compact);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("composer-options").is_none());
        assert!(
            vcx.debug_bounds("composer-mode").is_none(),
            "no chip without modes"
        );
    }

    // quick-panel / Mode in a conversation: the chip is the mode's name, not
    // colour alone.
    #[gpui_kit::test]
    fn the_mode_chip_follows_the_session_mode(cx: &mut gpui_kit::TestAppContext) {
        for (mode, selector) in [
            ("build", "composer-mode:Build"),
            ("review", "composer-mode:Review"),
        ] {
            let handle = pane_of(cx, with_modes(mode), Density::Compact);
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(vcx.debug_bounds(selector).is_some(), "{selector}");
        }
    }

    // quick-panel / Compact conversation: the HUD's composer floats and is lit
    // along its top edge, where the main window's has a border and no highlight.
    #[gpui_kit::test]
    fn compact_composer_is_a_pill_with_a_top_highlight(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _main) = pane(cx, 1, Density::Comfortable);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("composer-highlight").is_none());
        drop(vcx);
        let (handle, _pane) = pane(cx, 1, Density::Compact);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let line = vcx
            .debug_bounds("composer-highlight")
            .expect("the highlight shows");
        assert_eq!(f32::from(line.size.height), 1.);
    }

    /// An assistant reply from a view, and a render context at `density`.
    fn agent_reply(
        cx: &mut gpui_kit::TestAppContext,
        density: Density,
    ) -> (crate::session::Item, super::RenderCtx) {
        use std::collections::{HashMap, HashSet};
        let (_, pane) = pane(cx, 1, density);
        let mut view = crate::session::SessionView::new("test-agent", "s", "/w", "t");
        view.apply(&serde_json::json!({ "sessionUpdate": "agent_message_chunk",
            "messageId": "a1", "content": { "type": "text", "text": "an answer" } }));
        let item = view.items.last().expect("the reply").clone();
        let rc = cx.update(|cx| super::RenderCtx {
            p: *crate::theme::palette(cx),
            syntax: crate::theme::syntax(crate::theme::palette(cx)),
            weak: pane.downgrade(),
            density,
            smooth_scroll: Default::default(),
            expanded: HashSet::new(),
            running: false,
            last_turn_start: 0,
            last_ix: 0,
            turn_end: HashMap::new(),
            copied: None,
            block_scrolls: Default::default(),
            diff_cards: Default::default(),
            diff_card_h: Default::default(),
            cwd: String::new(),
            turn_user: HashMap::new(),
            undo_ready: false,
            undoable: HashSet::new(),
            redo_target: None,
            fork_points: HashSet::new(),
            diff_open: None,
            reverted_from: None,
            agent_id: "test-agent".into(),
            delegations: Default::default(),
            stream_fade: false,
            md: Default::default(),
            references: None,
            tool_content: false,
            developer: false,
            rem: gpui_kit::px(16.),
            sans: super::kit::sans_family(cx),
            mono: super::kit::mono_family(cx),
            mono_scale: super::kit::mono_scale(cx),
            radius: super::kit::radius(cx),
        });
        (item, rc)
    }

    // quick-panel / Looks like a HUD: assistant text without a card.
    #[gpui_kit::test]
    fn compact_assistant_message_has_no_card(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::Styled as _;
        let (item, rc) = agent_reply(cx, Density::Compact);
        let super::ItemKind::Agent { text } = &item.kind else {
            panic!("an assistant message");
        };
        let mut message = super::agent_message(0, &item, text, None, &rc);
        let style = message.style();
        assert!(style.background.is_none(), "no fill");
        assert!(style.border_color.is_none(), "no border");
        assert!(style.corner_radii.top_left.is_none(), "no rounded card");
    }

    #[gpui_kit::test]
    fn compact_prose_uses_the_system_font_at_hud_size(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::Styled as _;
        for (density, size) in [(Density::Compact, Some(14.5)), (Density::Comfortable, None)] {
            let (item, rc) = agent_reply(cx, density);
            let super::ItemKind::Agent { text } = &item.kind else {
                panic!("an assistant message");
            };
            let mut message = super::agent_message(0, &item, text, None, &rc);
            let text_style = &message.style().text;
            let font = text_style.font_family.as_ref().map(|f| f.as_ref());
            match size {
                Some(px) => {
                    assert_eq!(font, Some(crate::ui::kit::SYSTEM_UI));
                    assert_eq!(
                        text_style.font_size,
                        Some(gpui_kit::AbsoluteLength::Pixels(gpui_kit::px(px)))
                    );
                }
                None => assert_eq!(font, None, "the main window keeps the theme's font"),
            }
        }
    }

    // quick-panel / Transcript uses the panel's colours
    #[cfg(not(target_family = "wasm"))]
    #[gpui_kit::test]
    fn a_pane_given_the_hud_palette_paints_its_transcript_with_it(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::quick::hud::hud_palette;
        let (handle, pane) = pane(cx, 2, Density::Compact);
        let global = cx.update(|cx| *crate::theme::palette(cx));
        let hud = hud_palette(&crate::theme::Palette::light(), false);
        assert_ne!(hud, global);
        let render = |cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                window.refresh();
                window.render_frame(cx)
            })
            .unwrap()
        };
        let unset = pane.read_with(cx, |p, _| p.transcript.sigs.clone());
        assert!(!unset.is_empty());

        // A pane without a palette uses the app's.
        assert_eq!(pane.read_with(cx, |p, cx| p.palette(cx)), global);

        // With one, the rows are built from it: their signatures change.
        pane.update(cx, |p, cx| p.set_palette(Some(hud), cx));
        render(cx);
        assert_eq!(pane.read_with(cx, |p, cx| p.palette(cx)), hud);
        let themed = pane.read_with(cx, |p, _| p.transcript.sigs.clone());
        assert_ne!(themed, unset, "rows were rebuilt with the HUD palette");

        // Back to none: the app's palette again, the same rows as before.
        pane.update(cx, |p, cx| p.set_palette(None, cx));
        render(cx);
        assert_eq!(pane.read_with(cx, |p, cx| p.palette(cx)), global);
        assert_eq!(pane.read_with(cx, |p, _| p.transcript.sigs.clone()), unset);
    }

    // quick-panel / Transcript uses the panel's colours: code and markdown take
    // the palette they are given instead of reading the app's.
    #[test]
    fn code_and_markdown_take_the_palette_they_are_given() {
        use gpui_kit::Styled as _;
        let mut p = crate::theme::Palette::dark();
        p.bg = gpui_kit::red();
        p.muted = gpui_kit::green();
        p.border = gpui_kit::blue();
        let mut block = super::code_block("let x = 1;".into(), &p, &"IBM Plex Mono".into(), 1.);
        let style = block.style();
        assert_eq!(style.background, Some(p.bg.into()));
        assert_eq!(style.border_color, Some(p.border));
        assert_eq!(style.text.color, Some(p.muted));

        // The markdown view is handed the palette (no global read to override).
        let md = super::md::Kept::default().markdown("m", "`code`", &p);
        assert_eq!(md.palette(), &p);
    }

    #[test]
    fn compact_limits_are_below_comfortable() {
        let (c, k) = (Density::Comfortable, Density::Compact);
        assert!(k.output_lines() < c.output_lines());
        assert!(k.read_lines() < c.read_lines());
        assert!(k.diff_block_h() < c.diff_block_h());
        assert!(k.column_max() < c.column_max());
        assert!(k.hover_actions() && !c.hover_actions());
        assert!(!k.has_panels() && c.has_panels());
        // One line at rest, growing to six; the main window's composer is
        // taller at rest.
        assert_eq!(k.composer_lines(), (1, 6));
        assert!(k.composer_lines().0 < c.composer_lines().0);
        assert!(k.composer_lines().1 < c.composer_lines().1);
    }

    #[gpui_kit::test]
    #[ignore = "timing measurement, run by hand"]
    fn compact_frame_cost_stays_within_comfortable(cx: &mut gpui_kit::TestAppContext) {
        fn measure(cx: &mut gpui_kit::TestAppContext, density: Density) -> f64 {
            let (handle, pane) = pane(cx, 1600, density);
            cx.update_window(handle, |_, window, cx| {
                pane.update(cx, |pane, _| {
                    pane.expanded.insert("tool-t0".into());
                });
                for _ in 0..3 {
                    window.refresh();
                    window.render_frame(cx);
                }
                let frames = 60;
                let started = std::time::Instant::now();
                for _ in 0..frames {
                    pane.update(cx, |pane, _| {
                        pane.transcript.list.scroll_by(gpui_kit::px(-40.))
                    });
                    window.refresh();
                    window.render_frame(cx);
                }
                started.elapsed().as_secs_f64() * 1000. / f64::from(frames)
            })
            .unwrap()
        }
        let comfortable = measure(cx, Density::Comfortable);
        let compact = measure(cx, Density::Compact);
        eprintln!(
            "compact_frame_cost: comfortable {comfortable:.1} ms/frame, compact {compact:.1} ms/frame"
        );
        assert!(
            compact <= comfortable * 1.1,
            "compact {compact:.1} ms vs comfortable {comfortable:.1} ms"
        );
    }
}

#[cfg(test)]
mod split_tests {
    use serde_json::{Value, json};

    use super::super::session_pane::{SessionPane, open_pane_for_test};
    use super::perf::big_session;

    struct Harness {
        handle: gpui_kit::AnyWindowHandle,
        app: gpui_kit::Entity<SessionPane>,
        rpc: std::rc::Rc<crate::rpc::RpcClient>,
        requests: async_channel::Receiver<String>,
    }

    fn app_with(
        cx: &mut gpui_kit::TestAppContext,
        view: crate::session::SessionView,
        methods: Value,
    ) -> Harness {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        store
            .runtime_mut_for_test("test-agent")
            .connection
            .capabilities = Some(json!({ "methods": methods }));
        let (handle, app) = open_pane_for_test(cx, store, view);
        Harness {
            handle,
            app,
            rpc,
            requests,
        }
    }

    #[gpui_kit::test]
    fn an_expanded_large_group_becomes_one_row_per_block(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;
        let Harness { handle, app, .. } = app_with(cx, big_session(300), json!([]));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // Running and collapsed: the user prompt, then one row with the
            // "+N previous" toggle and the last two calls.
            let rows = |app: &gpui_kit::Entity<SessionPane>, cx: &mut gpui_kit::App| {
                app.read(cx).transcript.list.item_count()
            };
            assert_eq!(rows(&app, cx), 2);
            app.update(cx, |app, cx| {
                app.expanded.insert("tool-t0".into());
                cx.notify();
            });
            window.render_frame(cx);
            // Expanded: the prompt, the header, and a row per call.
            assert_eq!(rows(&app, cx), 1 + 1 + 300);
            app.update(cx, |app, cx| {
                app.expanded.remove("tool-t0");
                cx.notify();
            });
            window.render_frame(cx);
            assert_eq!(rows(&app, cx), 2);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn shortened_output_is_fetched_whole(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let mut view = big_session(3);
        // A page with no events still marks the shortened tool calls it names.
        view.history_page(&json!({
            "events": [],
            "history": { "complete": true },
            "truncated": [
                { "tool_call_id": "t1", "part": "result", "full_bytes": 50000 },
                { "tool_call_id": "t2", "part": "arguments", "path": "/command", "full_bytes": 9000 }
            ],
        }));
        let t1 = view.truncated_tool("t1").unwrap();
        assert_eq!(t1.truncated_result, Some(50000));
        assert_eq!(
            view.truncated_tool("t2").unwrap().truncated_args,
            Some(9000)
        );
        use gpui_kit::AppContext as _;
        let Harness {
            handle,
            app,
            rpc,
            requests,
        } = app_with(cx, view, json!(["querymt/session/toolContent"]));
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, _| {
                app.expanded.insert("t1".into());
            });
            window.render_frame(cx);
            app.update(cx, |app, cx| app.load_tool_content("t1", "result", cx));
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        let request: Value = serde_json::from_str(&requests.try_recv().unwrap()).unwrap();
        assert_eq!(request["method"], "_querymt/session/toolContent");
        assert_eq!(request["params"]["toolCallId"], "t1");
        assert_eq!(request["params"]["part"], "result");
        let full =
            json!({ "stdout": "the whole output", "stderr": "", "exit_code": 0 }).to_string();
        rpc.handle(&json!({ "id": request["id"], "result": { "content": full } }).to_string());
        cx.run_until_parked();
        cx.update(|cx| {
            let call = app.read(cx).view(cx).unwrap().truncated_tool("t1").unwrap();
            assert_eq!(call.truncated_result, None);
            let crate::session::result_view::ResultView::Shell(shell) = call.view() else {
                panic!("the full result is the shell's envelope");
            };
            assert_eq!(shell.copy_text(), "the whole output");
            assert!(call.fetch.is_none());
        });
    }
}

/// Export the transcript metrics of a large session to a collector (run with
/// `OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4317 cargo test -- --ignored
/// --nocapture transcript_telemetry_export`).
#[cfg(test)]
mod perf_export {
    use gpui_kit::test::TestWindowExt as _;

    use super::super::session_pane::open_pane_for_test;
    use super::perf::big_session;

    #[gpui_kit::test]
    #[ignore = "needs a running OTLP collector"]
    fn transcript_telemetry_export(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        assert!(
            crate::telemetry::init(false).is_some(),
            "set OTEL_EXPORTER_OTLP_ENDPOINT"
        );
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let (handle, app) = open_pane_for_test(
            cx,
            crate::store::automations::schedule_ui_fixture(),
            big_session(1600),
        );
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, _| {
                app.expanded.insert("tool-t0".into());
            });
            for _ in 0..120 {
                app.update(cx, |app, _| {
                    app.transcript.list.scroll_by(gpui_kit::px(-40.))
                });
                window.refresh();
                window.render_frame(cx);
            }
        })
        .unwrap();
        crate::telemetry::shutdown();
    }
}

#[cfg(test)]
mod more_lines_tests {
    use super::clipped;

    #[test]
    fn clipped_keeps_the_first_lines() {
        let text = "a\nb\nc\nd\n";
        assert_eq!(clipped(text, 2), "a\nb");
        assert_eq!(clipped(text, 4), "a\nb\nc\nd");
        assert_eq!(clipped(text, usize::MAX), "a\nb\nc\nd");
        assert_eq!(clipped("one", 1), "one");
    }
}

#[cfg(test)]
mod find_tests {
    use gpui_kit::AppContext as _;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;

    use super::super::find;
    use super::super::session_pane::{SessionPane, open_pane_for_test};
    use crate::session::SessionView;

    /// A user message with front matter, then a reply.
    fn conversation() -> SessionView {
        let mut view = SessionView::new("test-agent", "s", "/w", "find");
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": { "type": "text",
                "text": "---\nsource: cron\n---\n\n  check the **token**  \n" } }),
        );
        view.apply(
            &json!({ "sessionUpdate": "agent_message_chunk", "messageId": "a1",
            "content": { "type": "text", "text": "the token is *fine*" } }),
        );
        view
    }

    fn open(
        cx: &mut gpui_kit::TestAppContext,
        view: SessionView,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<SessionPane>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let (handle, pane) =
            open_pane_for_test(cx, crate::store::automations::schedule_ui_fixture(), view);
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        (handle, pane)
    }

    // add-session-find: the index reads what the renderers build.
    #[gpui_kit::test]
    fn views_of_matches_what_the_rows_build(cx: &mut gpui_kit::TestAppContext) {
        let (_handle, pane) = open(cx, conversation());
        let (mut built, mut expected) = cx.update(|cx| {
            let pane = pane.read(cx);
            let items = &pane.view(cx).expect("a session").items;
            let expected: Vec<(String, String)> = items.iter().flat_map(find::views_of).collect();
            (pane.transcript.md.built(), expected)
        });
        built.sort();
        expected.sort();
        assert_eq!(expected.len(), 2, "a user message and a reply");
        assert_eq!(built, expected);
        let user = expected.iter().find(|(id, _)| id == "umd-user-u1").unwrap();
        assert_eq!(user.1, "check the **token**", "front matter is split off");
    }
}

/// Slash commands in the transcript (slash-command-transcript).
#[cfg(test)]
mod command_tests {
    use gpui_kit::AppContext as _;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;

    use super::super::find;
    use super::super::session_pane::{SessionPane, open_pane_for_test};
    use crate::session::SessionView;

    const TEMPLATE: &str = "The user invoked the slash command `/explain` with: closures";

    fn record(name: &str, arguments: &str, source: &str, effect: &str) -> serde_json::Value {
        json!({ "querymt": { "slashCommand": {
            "name": name, "arguments": arguments, "source": source, "effect": effect } } })
    }

    fn explain() -> SessionView {
        let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": { "type": "text", "text": TEMPLATE },
            "_meta": record("explain", "closures", "project", "prompt") }),
        );
        view
    }

    fn compacting(meta: Option<serde_json::Value>) -> SessionView {
        let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
        let mut update = json!({ "sessionUpdate": "compaction_update", "compactionId": "c1",
            "status": "in_progress" });
        if let Some(meta) = meta {
            update["_meta"] = meta;
        }
        view.apply(&update);
        view.apply(
            &json!({ "sessionUpdate": "compaction_summary_chunk", "compactionId": "c1",
            "content": { "type": "text", "text": "the summary" } }),
        );
        view.apply(
            &json!({ "sessionUpdate": "compaction_update", "compactionId": "c1",
            "status": "completed" }),
        );
        view
    }

    fn open(
        cx: &mut gpui_kit::TestAppContext,
        view: SessionView,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<SessionPane>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let (handle, pane) =
            open_pane_for_test(cx, crate::store::automations::schedule_ui_fixture(), view);
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        (handle, pane)
    }

    fn expand(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        pane: &gpui_kit::Entity<SessionPane>,
        key: String,
    ) {
        cx.update_window(handle, |_, window, cx| {
            pane.update(cx, |pane, cx| {
                pane.expanded.insert(key);
                cx.notify();
            });
            window.render_frame(cx);
        })
        .unwrap();
    }

    fn key_of(pane: &gpui_kit::Entity<SessionPane>, cx: &mut gpui_kit::TestAppContext) -> String {
        cx.update(|cx| {
            pane.read(cx).view(cx).expect("a session").items[0]
                .key
                .clone()
        })
    }

    #[gpui_kit::test]
    fn prompt_command_bubble_shows_the_typed_text(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(cx, explain());
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("user-command-name").is_some(),
            "`/explain` is drawn apart"
        );
        assert!(
            vcx.debug_bounds("user-command-expansion").is_none(),
            "the expansion is hidden by default"
        );
        drop(vcx);
        // The bubble's Markdown is what was typed after the name, never the
        // template the model received.
        let built = cx.update(|cx| pane.read(cx).transcript.md.built());
        assert_eq!(
            built,
            vec![("umd-user-u1".to_owned(), "closures".to_owned())]
        );
        let indexed: Vec<_> = cx.update(|cx| {
            pane.read(cx)
                .view(cx)
                .unwrap()
                .items
                .iter()
                .flat_map(find::views_of)
                .collect()
        });
        assert_eq!(indexed, built);
        let text = cx.update(|cx| match &pane.read(cx).view(cx).unwrap().items[0].kind {
            crate::session::ItemKind::User { text, .. } => text.clone(),
            _ => panic!("a user row"),
        });
        assert_eq!(text, "/explain closures");
    }

    #[gpui_kit::test]
    fn expanded_prompt_on_demand(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(cx, explain());
        let key = key_of(&pane, cx);
        expand(cx, handle, &pane, super::expansion_key(&key));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("user-command-expansion").is_some(),
            "the expanded prompt shows under the bubble"
        );
    }

    #[gpui_kit::test]
    fn a_message_without_a_record_has_no_command_form(cx: &mut gpui_kit::TestAppContext) {
        let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": { "type": "text", "text": "/tmp is full, why?" } }),
        );
        let (handle, pane) = open(cx, view);
        let key = key_of(&pane, cx);
        expand(cx, handle, &pane, super::expansion_key(&key));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("user-command-name").is_none());
        assert!(vcx.debug_bounds("user-command-expansion").is_none());
        drop(vcx);
        let built = cx.update(|cx| pane.read(cx).transcript.md.built());
        assert_eq!(
            built,
            vec![("umd-user-u1".to_owned(), "/tmp is full, why?".to_owned())]
        );
    }

    #[gpui_kit::test]
    fn copy_copies_the_typed_text(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = open(cx, explain());
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        // The actions show while the pointer is over the message.
        let name = vcx.debug_bounds("user-command-name").expect("the bubble");
        vcx.simulate_mouse_move(name.center(), None, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
        let copy = vcx
            .debug_bounds("user-copy")
            .expect("the copy button shows on hover");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("/explain closures"));
    }

    #[gpui_kit::test]
    fn manual_compaction_names_the_command_and_shows_instructions(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let meta = record("compact", "keep the API decisions", "builtin", "action");
        let (handle, pane) = open(cx, compacting(Some(meta)));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("compaction-command").is_some());
        assert!(vcx.debug_bounds("compaction-request").is_some());
        assert!(vcx.debug_bounds("compaction-instructions").is_none());
        drop(vcx);
        let (key, requested) = cx.update(|cx| {
            let row = &pane.read(cx).view(cx).unwrap().items[0];
            match &row.kind {
                crate::session::ItemKind::Compaction(c) => (row.key.clone(), c.requested.clone()),
                _ => panic!("a compaction row"),
            }
        });
        assert_eq!(requested.as_deref(), Some("keep the API decisions"));
        // The full instructions are in the details.
        expand(cx, handle, &pane, key);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("compaction-instructions").is_some());
    }

    #[gpui_kit::test]
    fn manual_compaction_without_instructions_names_only_the_command(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let meta = record("compact", "", "builtin", "action");
        let (handle, _pane) = open(cx, compacting(Some(meta)));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("compaction-command").is_some());
        assert!(vcx.debug_bounds("compaction-request").is_none());
    }

    #[gpui_kit::test]
    fn automatic_compaction_row_is_unchanged(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(cx, compacting(None));
        let key = key_of(&pane, cx);
        expand(cx, handle, &pane, key);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("compaction-command").is_none());
        assert!(vcx.debug_bounds("compaction-request").is_none());
        assert!(vcx.debug_bounds("compaction-instructions").is_none());
    }

    const WORKTREE_ACTION: &str = r#"{ "sessionUpdate": "available_commands_update",
        "availableCommands": [{ "name": "worktree", "description": "",
            "_meta": { "querymt": { "source": "builtin", "effect": "action" } } }] }"#;

    fn worktree_reply(text: &str, code: Option<&str>) -> serde_json::Value {
        let mut querymt = json!({ "slashCommand": {
            "name": "worktree", "arguments": "list", "source": "builtin", "effect": "action" } });
        if let Some(code) = code {
            querymt["slashCommandError"] = json!(code);
        }
        json!({ "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text },
            "_meta": { "querymt": querymt } })
    }

    fn replying(text: &str, code: Option<&str>) -> SessionView {
        let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
        view.apply(&worktree_reply(text, code));
        view
    }

    fn sending() -> SessionView {
        let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
        view.apply(&serde_json::from_str(WORKTREE_ACTION).unwrap());
        view.prompt_optimistic("c1", &[json!({ "type": "text", "text": "/worktree list" })]);
        view
    }

    #[gpui_kit::test]
    fn command_row_is_not_a_prompt_bubble(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = open(cx, replying("[]", None));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("command-row").is_some());
        assert!(vcx.debug_bounds("command-icon").is_some());
        assert!(vcx.debug_bounds("command-name").is_some());
        assert!(vcx.debug_bounds("command-arguments").is_some());
        // None of the prompt bubble's parts, and no state mark when done.
        assert!(vcx.debug_bounds("user-command-name").is_none());
        assert!(vcx.debug_bounds("user-copy").is_none());
        assert!(vcx.debug_bounds("command-running").is_none());
        assert!(vcx.debug_bounds("command-failed").is_none());
        // The reply is output under the row, not an assistant reply.
        assert!(vcx.debug_bounds("command-output").is_some());
    }

    #[gpui_kit::test]
    fn failed_command_shows_the_alert_and_its_message(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(cx, replying("The owner is busy.", Some("owner_active")));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("command-failed").is_some());
        assert!(vcx.debug_bounds("command-running").is_none());
        assert!(vcx.debug_bounds("command-output").is_some());
        drop(vcx);
        let output = cx.update(|cx| match &pane.read(cx).view(cx).unwrap().items[0].kind {
            crate::session::ItemKind::Command { output, .. } => output.clone(),
            _ => panic!("a command row"),
        });
        assert_eq!(output, "The owner is busy.");
    }

    #[gpui_kit::test]
    fn running_command_shows_the_spinner_and_no_output(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = open(cx, sending());
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("command-running").is_some());
        assert!(vcx.debug_bounds("command-failed").is_none());
        assert!(vcx.debug_bounds("command-output").is_none(), "no block");
        assert!(vcx.debug_bounds("user-copy").is_none(), "no prompt bubble");
    }

    #[gpui_kit::test]
    fn long_output_is_clipped_with_more(cx: &mut gpui_kit::TestAppContext) {
        let long = (1..=120)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (handle, _pane) = open(cx, replying(&long, None));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("command-more").is_some());
        drop(vcx);
        let (handle, _pane) = open(cx, replying("one\ntwo", None));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("command-more").is_none());
    }

    #[gpui_kit::test]
    fn copy_copies_the_shown_output(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = open(cx, replying(r#"{"a":1}"#, None));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let name = vcx.debug_bounds("command-name").expect("the row");
        vcx.simulate_mouse_move(name.center(), None, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
        let copy = vcx
            .debug_bounds("command-copy")
            .expect("the copy button shows on hover");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("{\n  \"a\": 1\n}"));
    }

    #[test]
    fn a_running_command_row_reads_running_the_command() {
        assert_eq!(super::activity(&sending()).0, "Running /worktree…");
        assert_ne!(
            super::activity(&replying("[]", None)).0,
            "Running /worktree…"
        );
    }

    #[test]
    fn an_active_compaction_still_reads_compacting_context() {
        let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": { "type": "text", "text": "hi" } }),
        );
        view.apply(
            &json!({ "sessionUpdate": "compaction_update", "compactionId": "c1",
            "status": "in_progress" }),
        );
        assert_eq!(super::activity(&view).0, crate::session::COMPACTING_LABEL);
    }

    #[test]
    fn a_local_compact_prompt_reads_sending_until_the_compaction_starts() {
        let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
        view.prompt_optimistic(
            "c1",
            &[json!({ "type": "text", "text": "/compact keep X" })],
        );
        assert_eq!(super::activity(&view).0, "Sending prompt…");
    }
}

#[cfg(test)]
mod delegate_pill_tests {
    use gpui_kit::AppContext as _;
    use gpui_kit::assets::IconName;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;

    use super::super::session_pane::{SessionPane, open_pane_for_test};
    use super::{PillState, QUEUED_PILL_TIP};
    use crate::session::SessionView;

    /// A session with one delegate call `t1` to `coder` whose delegation shows
    /// `stage` (`None`: the agent reports no stage), with no child session.
    fn delegating(stage: Option<&str>) -> SessionView {
        let mut view = SessionView::new("test-agent", "s", "/w", "delegate");
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": { "type": "text", "text": "split the work" } }),
        );
        view.apply(&json!({ "sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": "delegate", "status": "completed",
            "rawInput": { "target_agent_id": "coder", "objective": "fix the build" } }));
        if let Some(stage) = stage {
            view.apply(
                &json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1",
                "_meta": { "querymt": { "delegation": {
                    "delegationId": "d1", "stage": stage } } } }),
            );
        }
        // A running turn shows its tool rows.
        view.phase = "running".into();
        view
    }

    fn call_of(view: &SessionView) -> std::sync::Arc<crate::session::ToolCall> {
        view.items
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
            .expect("the delegate call")
    }

    fn open(
        cx: &mut gpui_kit::TestAppContext,
        view: SessionView,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<SessionPane>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let (handle, pane) =
            open_pane_for_test(cx, crate::store::automations::schedule_ui_fixture(), view);
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        (handle, pane)
    }

    fn shown(
        pane: &gpui_kit::Entity<SessionPane>,
        cx: &mut gpui_kit::TestAppContext,
    ) -> Option<String> {
        cx.update(|cx| {
            pane.read(cx)
                .current_ref(cx)
                .map(|r| format!("{:?}", r.key))
        })
    }

    // desktop-delegation-status / Queued delegation shows a queued pill
    #[test]
    fn queued_delegation_shows_a_queued_pill_text_and_tooltip() {
        let call = call_of(&delegating(Some("queued")));
        let state = PillState::of(&call);
        assert_eq!(state, PillState::Queued);
        let (icon, text) = state.mark("coder");
        assert!(matches!(icon, IconName::Clock));
        assert_eq!(text, "coder · queued");
        let tip = state.tip().expect("a queued pill explains itself");
        assert_eq!(tip, QUEUED_PILL_TIP);
        assert!(tip.contains("[agent.delegation] max_parallel"), "{tip}");
    }

    #[gpui_kit::test]
    fn queued_delegation_shows_a_queued_pill(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = open(cx, delegating(Some("queued")));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("delegate-pill-t1").is_some(),
            "the pill shows"
        );
    }

    // desktop-delegation-status / Executing delegation without a child shows starting
    #[test]
    fn executing_delegation_without_a_child_shows_starting() {
        let call = call_of(&delegating(Some("executing")));
        let state = PillState::of(&call);
        assert_eq!(state, PillState::Starting);
        let (icon, text) = state.mark("coder");
        assert!(matches!(icon, IconName::Hourglass));
        assert_eq!(text, "coder · starting");
        assert_eq!(state.tip(), None, "no link and nothing to explain");
    }

    #[test]
    fn pills_without_a_stage_or_with_a_child_keep_their_look() {
        let inert = call_of(&delegating(None));
        assert_eq!(PillState::of(&inert), PillState::Inert);
        let (icon, text) = PillState::Inert.mark("coder");
        assert!(matches!(icon, IconName::ArrowUpRight));
        assert_eq!(text, "coder");

        let mut linked = delegating(Some("queued"));
        linked.apply(
            &json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1",
            "content": [{ "type": "session", "sessionId": "c1" }] }),
        );
        let call = call_of(&linked);
        assert_eq!(PillState::of(&call), PillState::Linked);
        assert_eq!(PillState::Linked.mark("coder").1, "coder");
        assert_eq!(PillState::Linked.tip(), None);
    }

    // desktop-delegation-status / Queued pill of a cancelled delegation
    #[test]
    fn queued_pill_of_a_cancelled_delegation() {
        let mut view = delegating(Some("queued"));
        assert_eq!(PillState::of(&call_of(&view)), PillState::Queued);

        view.apply(
            &json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1",
            "_meta": { "querymt": { "delegation": {
                "delegationId": "d1", "stage": null } } } }),
        );

        let call = call_of(&view);
        assert_eq!(call.delegation_stage, None);
        let state = PillState::of(&call);
        assert_eq!(state, PillState::Inert);
        let (icon, text) = state.mark("coder");
        assert!(matches!(icon, IconName::ArrowUpRight));
        assert_eq!(text, "coder", "no `queued` any more");
        assert_eq!(state.tip(), None, "no tooltip");
    }

    // desktop-delegation-status / Clicking a queued pill does not toggle the card
    #[gpui_kit::test]
    fn clicking_a_queued_pill_does_not_toggle_the_card(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(cx, delegating(Some("queued")));
        let before = shown(&pane, cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let pill = vcx
            .debug_bounds("delegate-pill-t1")
            .expect("the pill shows");
        vcx.simulate_click(pill.center(), gpui_kit::Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
        drop(vcx);

        assert!(
            cx.update(|cx| !pane.read(cx).expanded.contains("t1")),
            "the card stays collapsed"
        );
        assert_eq!(shown(&pane, cx), before, "the shown session is unchanged");
    }

    // desktop-delegation-status / Clicking the header row still toggles the card
    #[gpui_kit::test]
    fn clicking_the_header_row_still_toggles_the_card(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(cx, delegating(Some("queued")));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let row = vcx.debug_bounds("tool-row-t1").expect("the row shows");
        let pill = vcx
            .debug_bounds("delegate-pill-t1")
            .expect("the pill shows");
        // On the row, away from the pill: on its icon at the left edge.
        let spot = gpui_kit::point(row.origin.x + gpui_kit::px(10.), row.center().y);
        assert!(!pill.contains(&spot), "the spot is outside the pill");
        vcx.simulate_click(spot, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
        drop(vcx);

        assert!(
            cx.update(|cx| pane.read(cx).expanded.contains("t1")),
            "the card expands"
        );
    }
}

#[cfg(test)]
mod detached_tests {
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
    use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};
    use serde_json::{Value, json};

    use super::super::session_pane::{SessionPane, open_pane_for_test};
    use super::detached_notice_text;
    use crate::rpc::RpcClient;
    use crate::session::SessionView;

    struct Rig {
        handle: AnyWindowHandle,
        pane: Entity<SessionPane>,
        rpc: Rc<RpcClient>,
        requests: async_channel::Receiver<String>,
    }

    fn detached(label: Option<&str>) -> Value {
        let mut attachment = json!({
            "state": "detached", "reason": "owner_unreachable", "nodeId": "12D3KooWabc",
        });
        if let Some(label) = label {
            attachment["nodeLabel"] = json!(label);
        }
        attachment
    }

    /// A pane showing a remote session loaded with `attachment`, on an agent
    /// that can reconnect it.
    fn rig(cx: &mut TestAppContext, attachment: Value) -> Rig {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        store
            .runtime_mut_for_test("test-agent")
            .connection
            .capabilities = Some(json!({ "methods": ["querymt/remote/attachSession"] }));
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let mut view = SessionView::new("test-agent", "s", "/w", "t");
        view.load(json!({ "_meta": { "querymt": { "remoteAttachment": attachment } } }));
        let (handle, pane) = open_pane_for_test(cx, store, view);
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        Rig {
            handle,
            pane,
            rpc,
            requests,
        }
    }

    impl Rig {
        fn sent(&self, cx: &mut TestAppContext) -> Vec<Value> {
            cx.run_until_parked();
            std::iter::from_fn(|| self.requests.try_recv().ok())
                .map(|line| serde_json::from_str(&line).expect("a JSON-RPC line"))
                .collect()
        }

        fn method(&self, cx: &mut TestAppContext, method: &str) -> Vec<Value> {
            self.sent(cx)
                .into_iter()
                .filter(|request| request["method"] == method)
                .collect()
        }

        fn reply(&self, cx: &mut TestAppContext, request: &Value, result: Value) {
            self.rpc
                .handle(&json!({ "id": request["id"], "result": result }).to_string());
            cx.run_until_parked();
            cx.update_window(self.handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
        }

        fn notice(&self, cx: &mut TestAppContext) -> Option<String> {
            cx.update(|cx| {
                let link = self.pane.read(cx).view(cx)?.remote_link.clone()?;
                detached_notice_text(&link)
            })
        }

        fn has_button(&self, cx: &mut TestAppContext, label: &str) -> bool {
            cx.update_window(self.handle, |_, window, _| {
                window.try_find_by_label(label).is_some()
            })
            .unwrap()
        }

        fn drawn(&self, cx: &mut TestAppContext) -> bool {
            let mut vcx = gpui_kit::VisualTestContext::from_window(self.handle, cx);
            vcx.debug_bounds("session-detached").is_some()
        }

        fn press_reconnect(&self, cx: &mut TestAppContext) {
            cx.update_window(self.handle, |_, window, cx| {
                window.click("session-reconnect", cx)
            })
            .unwrap();
        }

        /// Move the detached time of the shown session into the past, so a
        /// gate that counts from it is open.
        fn age(&self, cx: &mut TestAppContext, by: Duration) {
            self.pane.update(cx, |pane, cx| {
                let session = pane.session().expect("a session").clone();
                session.update(cx, |open, _| {
                    let detached = open
                        .view
                        .remote_link
                        .as_mut()
                        .and_then(|link| link.detached.as_mut())
                        .expect("detached");
                    detached.loaded_at = Instant::now() - by;
                });
            });
        }

        /// The window becomes the active one: the pane's activation
        /// observer runs, as it does for a user returning to the app.
        fn activate(&self, cx: &mut TestAppContext) {
            cx.update_window(self.handle, |_, window, _| window.activate_window())
                .unwrap();
            cx.run_until_parked();
        }

        /// The user switches to another window, so the pane's window is no
        /// longer active and a later [`Self::activate`] fires the observer
        /// again (activating the active window does not).
        fn activate_elsewhere(&self, cx: &mut TestAppContext) {
            let (other, _) = cx.update(|cx| {
                gpui_kit::open_window(Default::default(), cx, |_, cx| cx.new(|_| Elsewhere))
                    .unwrap()
            });
            cx.update_window(other, |_, window, _| window.activate_window())
                .unwrap();
            cx.run_until_parked();
        }

        fn composer_focused(&self, cx: &mut TestAppContext) -> bool {
            cx.update_window(self.handle, |_, window, cx| {
                self.pane.read(cx).composer_focused_for_test(window, cx)
            })
            .unwrap()
        }
    }

    /// Another window's content.
    struct Elsewhere;

    impl gpui_kit::Render for Elsewhere {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            gpui_kit::div()
        }
    }

    fn model_options(model: &str) -> Value {
        json!([{ "id": "model", "name": "Model", "type": "select", "currentValue": model,
            "options": [] }])
    }

    #[gpui_kit::test]
    fn session_opened_while_its_owner_is_offline(cx: &mut TestAppContext) {
        let rig = rig(cx, detached(Some("nas")));
        assert!(rig.drawn(cx), "the notice is drawn");
        assert_eq!(
            rig.notice(cx).as_deref(),
            Some("nas is unreachable \u{2014} showing the last saved copy.")
        );
        assert!(rig.has_button(cx, "Reconnect to nas"));
        let ready = cx.update(|cx| rig.pane.read(cx).readiness(None, cx));
        assert_eq!(ready, Ok(()), "the composer accepts a prompt");
    }

    #[gpui_kit::test]
    fn attached_remote_session_shows_no_notice(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            json!({ "state": "attached", "nodeId": "12D3KooWabc", "nodeLabel": "nas" }),
        );
        assert!(!rig.drawn(cx));
        assert_eq!(rig.notice(cx), None);
    }

    #[gpui_kit::test]
    fn notice_without_a_node_label(cx: &mut TestAppContext) {
        let rig = rig(cx, detached(None));
        assert!(
            rig.notice(cx)
                .unwrap()
                .starts_with("12D3KooWabc is unreachable")
        );
        assert!(rig.has_button(cx, "Reconnect to 12D3KooWabc"));
    }

    #[gpui_kit::test]
    fn reconnect_after_the_owner_is_back(cx: &mut TestAppContext) {
        let rig = rig(cx, detached(Some("nas")));
        rig.press_reconnect(cx);
        let attach = rig.method(cx, "_querymt/remote/attachSession");
        assert_eq!(attach.len(), 1);
        assert_eq!(attach[0]["params"]["session_id"], "s");
        assert_eq!(attach[0]["params"]["node_id"], "12D3KooWabc");

        rig.reply(
            cx,
            &attach[0],
            json!({ "attached": true, "config_options": model_options("m2") }),
        );

        assert_eq!(rig.notice(cx), None, "the notice is removed");
        assert!(!rig.drawn(cx));
        let model = cx.update(|cx| rig.pane.read(cx).view(cx).unwrap().model.clone());
        assert_eq!(model.as_deref(), Some("m2"));
        assert_eq!(
            rig.method(cx, "session/load").len(),
            1,
            "the session is loaded again"
        );
    }

    #[gpui_kit::test]
    fn reconnect_while_the_owner_is_still_offline(cx: &mut TestAppContext) {
        let rig = rig(cx, detached(Some("nas")));
        rig.press_reconnect(cx);
        let attach = rig.method(cx, "_querymt/remote/attachSession");
        rig.reply(
            cx,
            &attach[0],
            json!({ "attached": false, "config_options": [] }),
        );

        assert_eq!(rig.notice(cx).as_deref(), Some("nas is still unreachable."));
        assert!(rig.method(cx, "session/load").is_empty(), "no load is sent");
        assert!(rig.drawn(cx));
    }

    #[gpui_kit::test]
    fn reconnect_pressed_twice(cx: &mut TestAppContext) {
        let rig = rig(cx, detached(Some("nas")));
        rig.press_reconnect(cx);
        rig.press_reconnect(cx);
        assert_eq!(rig.method(cx, "_querymt/remote/attachSession").len(), 1);
    }

    #[gpui_kit::test]
    fn reconnect_by_keyboard(cx: &mut TestAppContext) {
        let rig = rig(cx, detached(Some("nas")));
        let mut focused = false;
        for _ in 0..30 {
            focused = cx
                .update_window(rig.handle, |_, window, cx| {
                    window.press("tab", cx);
                    window.find_by_label("Reconnect to nas").focused() == Some(true)
                })
                .unwrap();
            if focused {
                break;
            }
        }
        assert!(focused, "Tab reaches Reconnect");
        assert!(
            rig.method(cx, "_querymt/remote/attachSession").is_empty(),
            "moving the focus sends nothing"
        );
        cx.update_window(rig.handle, |_, window, cx| window.press("enter", cx))
            .unwrap();
        assert_eq!(rig.method(cx, "_querymt/remote/attachSession").len(), 1);
        // Reconnect sits right before the composer in the focus order.
        cx.update_window(rig.handle, |_, window, cx| window.press("tab", cx))
            .unwrap();
        assert!(rig.composer_focused(cx), "the composer follows Reconnect");
    }

    #[gpui_kit::test]
    fn window_activated_after_the_owner_is_back(cx: &mut TestAppContext) {
        let rig = rig(cx, detached(Some("nas")));
        rig.age(cx, Duration::from_secs(31));
        rig.activate(cx);
        let attach = rig.method(cx, "_querymt/remote/attachSession");
        assert_eq!(attach.len(), 1);
        rig.reply(
            cx,
            &attach[0],
            json!({ "attached": true, "config_options": [] }),
        );
        assert_eq!(rig.notice(cx), None);
        assert_eq!(rig.method(cx, "session/load").len(), 1);
    }

    #[gpui_kit::test]
    fn window_activated_again_within_30_seconds(cx: &mut TestAppContext) {
        let rig = rig(cx, detached(Some("nas")));
        rig.age(cx, Duration::from_secs(31));
        rig.activate(cx);
        let attach = rig.method(cx, "_querymt/remote/attachSession");
        rig.reply(
            cx,
            &attach[0],
            json!({ "attached": false, "config_options": [] }),
        );

        // The user leaves and comes back within 30 s: the observer runs, the
        // gate keeps it from sending.
        rig.activate_elsewhere(cx);
        rig.activate(cx);

        assert!(rig.method(cx, "_querymt/remote/attachSession").is_empty());
    }

    #[gpui_kit::test]
    fn window_activated_during_the_agents_cooldown(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            json!({ "state": "detached", "reason": "owner_unreachable",
                "nodeId": "12D3KooWabc", "nodeLabel": "nas", "retryAfterMs": 60000 }),
        );
        rig.age(cx, Duration::from_secs(40));
        // `age` replaced the load time but kept the parsed wait.
        rig.pane.update(cx, |pane, cx| {
            let session = pane.session().unwrap().clone();
            session.update(cx, |open, _| {
                let detached = open
                    .view
                    .remote_link
                    .as_mut()
                    .unwrap()
                    .detached
                    .as_mut()
                    .unwrap();
                detached.retry_after = Some(Duration::from_secs(60));
            });
        });
        rig.activate(cx);
        assert!(rig.method(cx, "_querymt/remote/attachSession").is_empty());
    }

    #[gpui_kit::test]
    fn automatic_attempt_while_the_owner_is_still_offline(cx: &mut TestAppContext) {
        let rig = rig(cx, detached(Some("nas")));
        rig.age(cx, Duration::from_secs(31));
        let before = rig.notice(cx);
        rig.activate(cx);
        let attach = rig.method(cx, "_querymt/remote/attachSession");
        assert_eq!(attach.len(), 1);
        rig.reply(
            cx,
            &attach[0],
            json!({ "attached": false, "config_options": [] }),
        );

        assert_eq!(rig.notice(cx), before, "the notice text is unchanged");
        assert!(rig.method(cx, "session/load").is_empty());
    }
}

#[cfg(test)]
mod diff_card_tests {
    use gpui_kit::AppContext as _;
    use gpui_kit::component::diff::DiffMode;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;

    use super::super::session_pane::open_pane_with_density_for_test;
    use super::{Density, SessionPane};
    use crate::session::SessionView;

    /// A session with the tool calls `calls`, as ACP `tool_call` updates.
    fn open(
        cx: &mut gpui_kit::TestAppContext,
        calls: Vec<serde_json::Value>,
        density: Density,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<SessionPane>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut view = SessionView::new("test-agent", "s", "/w", "diffs");
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": { "type": "text", "text": "edit" } }),
        );
        for call in calls {
            view.apply(&call);
        }
        // A running turn shows its tool rows.
        view.phase = "running".into();
        let (handle, pane) = open_pane_with_density_for_test(
            cx,
            crate::store::automations::schedule_ui_fixture(),
            view,
            density,
        );
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        (handle, pane)
    }

    fn expand(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        pane: &gpui_kit::Entity<SessionPane>,
        id: &str,
    ) {
        cx.update_window(handle, |_, window, cx| {
            pane.update(cx, |pane, cx| {
                pane.expanded.insert(id.into());
                cx.notify();
            });
            window.refresh();
            window.render_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn edit(id: &str, files: &[(&str, &str, &str)]) -> serde_json::Value {
        json!({ "sessionUpdate": "tool_call", "toolCallId": id, "title": "edit",
            "kind": "edit", "status": "completed",
            "content": files.iter().map(|(path, old, new)|
                json!({ "type": "diff", "path": path, "oldText": old, "newText": new }))
                .collect::<Vec<_>>() })
    }

    // desktop-diff-view / Edit card is coloured
    #[gpui_kit::test]
    fn edit_card_is_coloured(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            vec![edit(
                "e1",
                &[("src/lib.rs", "let total = 1;\n", "let count = 1;\n")],
            )],
            Density::Comfortable,
        );
        cx.update(|cx| assert!(pane.read(cx).diff_cards.is_empty(), "made on expand"));
        expand(cx, handle, &pane, "e1");
        cx.update(|cx| {
            let pane = pane.read(cx);
            let card = pane
                .diff_cards
                .get("e1")
                .expect("the expanded card's viewer");
            let state = card.state.read(cx);
            // Rust colours from the path, through the app's highlighter, and
            // word emphasis on the renamed identifier.
            assert_eq!(state.files()[0].language().as_ref(), "rs");
            assert_eq!(
                state.inline_unit(),
                Some(gpui_kit::component::diff::DiffInlineUnit::Word)
            );
            assert_eq!((card.added, card.removed), (1, 1));
        });
        // Collapsing the card drops its viewer.
        cx.update_window(handle, |_, window, cx| {
            pane.update(cx, |pane, cx| {
                pane.expanded.clear();
                cx.notify();
            });
            window.refresh();
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| assert!(pane.read(cx).diff_cards.is_empty()));
    }

    // desktop-diff-view / Multi-file edit card
    #[gpui_kit::test]
    fn multi_file_edit_card(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            vec![edit(
                "m1",
                &[("src/a.rs", "a\n", "b\n"), ("src/b.rs", "c\n", "d\n")],
            )],
            Density::Comfortable,
        );
        expand(cx, handle, &pane, "m1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("diff-header-src/a.rs").is_some(),
            "a.rs header"
        );
        assert!(
            vcx.debug_bounds("diff-header-src/b.rs").is_some(),
            "b.rs header"
        );
        // Two one-line files: far shorter than the diff block.
        let body = vcx.debug_bounds("diff-card-m1").expect("the card's diff");
        let max = vcx.update(|_, cx| block_max(Density::Comfortable, cx));
        assert!(body.size.height > gpui_kit::px(0.));
        assert!(body.size.height < max / 2., "{:?}", body.size.height);
    }

    // desktop-diff-view / Short edit card fits its diff (with file headers)
    #[gpui_kit::test]
    fn multi_file_edit_card_fits_its_diff(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            vec![edit(
                "m1",
                &[("src/a.rs", "a\n", "b\n"), ("src/b.rs", "c\n", "d\n")],
            )],
            Density::Comfortable,
        );
        let (body, line) = card_and_line(cx, handle, &pane, "m1", "f1", 1, 1);
        let line = line.expect("the last file's line is drawn");
        let gap = f32::from(body.bottom() - line.bottom()).abs();
        assert!(gap < 2., "{gap}px between the last line and the card's end");
    }

    /// Tallest a card's diff grows at `density`.
    fn block_max(density: Density, cx: &gpui_kit::App) -> gpui_kit::Pixels {
        super::kit::mono_px_at(super::kit::mono_scale(cx), density.diff_block_h())
    }

    /// Expand the edit card `id` with markers on the modified lines
    /// 1..=`lines` of `path`, and return the card's diff and the bounds of
    /// its line `last`.
    fn card_and_line(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        pane: &gpui_kit::Entity<SessionPane>,
        id: &str,
        path: &str,
        lines: usize,
        last: usize,
    ) -> (
        gpui_kit::Bounds<gpui_kit::Pixels>,
        Option<gpui_kit::Bounds<gpui_kit::Pixels>>,
    ) {
        super::super::diff_view::probe::LINES
            .with(|l| *l.borrow_mut() = Some((path.into(), lines)));
        expand(cx, handle, pane, id);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        // `debug_bounds` takes static selectors; a test leaks these few.
        let body = vcx
            .debug_bounds(format!("diff-card-{id}").leak())
            .expect("the card's diff");
        let line = vcx.debug_bounds(format!("diff-line-{last}").leak());
        (body, line)
    }

    // desktop-diff-view / Short edit card fits its diff
    #[gpui_kit::test]
    fn short_edit_card_fits_its_diff(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", "a\nb\nc\n", "a\nB\nc\n")])],
            Density::Comfortable,
        );
        let (body, line) = card_and_line(cx, handle, &pane, "e1", "f0", 3, 3);
        let line = line.expect("the last line is drawn");
        // The diff ends with its last line: no empty space under it.
        let gap = f32::from(body.bottom() - line.bottom()).abs();
        assert!(gap < 1., "{gap}px between the last line and the card's end");
        let max = cx.update(|cx| block_max(Density::Comfortable, cx));
        assert!(body.size.height < max);
    }

    // desktop-diff-view / Wide edit card keeps its last line clear of the
    // scrollbar
    #[gpui_kit::test]
    fn wide_edit_card_leaves_room_for_the_scrollbar(cx: &mut gpui_kit::TestAppContext) {
        let wide = format!("let x = \"{}\";\n", "w".repeat(400));
        let (handle, pane) = open(
            cx,
            vec![edit(
                "e1",
                &[("src/lib.rs", "a\nb\nc\n", &format!("a\n{wide}c\n"))],
            )],
            Density::Comfortable,
        );
        let (body, line) = card_and_line(cx, handle, &pane, "e1", "f0", 3, 3);
        let line = line.expect("the last line is drawn");
        // The kit's horizontal scrollbar lies over the bottom of the viewer:
        // the last line ends right above it.
        let bar = gpui_kit::component::scroll::Scrollbar::width();
        let gap = f32::from(body.bottom() - line.bottom() - bar).abs();
        assert!(
            gap < 1.,
            "{gap}px off the scrollbar's room under the last line"
        );
    }

    // desktop-diff-view / Long edit card scrolls in the diff block
    #[gpui_kit::test]
    fn long_edit_card_is_capped(cx: &mut gpui_kit::TestAppContext) {
        let old: String = (0..200).map(|n| format!("old {n}\n")).collect();
        let new: String = (0..200).map(|n| format!("new {n}\n")).collect();
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", &old, &new)])],
            Density::Comfortable,
        );
        let (body, line) = card_and_line(cx, handle, &pane, "e1", "f0", 200, 200);
        let max = cx.update(|cx| block_max(Density::Comfortable, cx));
        assert_eq!(body.size.height, max);
        assert!(
            line.is_none(),
            "the last line is below the block, not drawn"
        );
    }

    /// Height of the expanded edit card `id`'s viewer, after `frames` frames.
    fn diff_card_height(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        id: &str,
    ) -> gpui_kit::Pixels {
        cx.update_window(handle, |_, window, cx| {
            window.refresh();
            for _ in 0..3 {
                window.render_frame(cx);
            }
        })
        .unwrap();
        cx.run_until_parked();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        // `debug_bounds` takes static selectors; a test leaks these few.
        vcx.debug_bounds(format!("diff-card-{id}").leak())
            .expect("the edit card's viewer is drawn")
            .size
            .height
    }

    fn toggle_wrap(
        cx: &mut gpui_kit::TestAppContext,
        pane: &gpui_kit::Entity<SessionPane>,
        id: &str,
    ) {
        cx.update(|cx| {
            pane.update(cx, |pane, cx| {
                let key = crate::ui::session_view::tool_cards::wrap_key(id);
                if !pane.expanded.remove(&key) {
                    pane.expanded.insert(key);
                }
                cx.notify();
            })
        });
    }

    /// With `layout` and wrapping on, the height of the card of one added
    /// long line, and the height of the row the kit laid that line out in:
    /// the card is that row and the hunk's bar, nothing more or less.
    fn wrapped_card(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        pane: &gpui_kit::Entity<SessionPane>,
        layout: crate::store::DiffLayout,
    ) -> (f32, f32) {
        use gpui_kit::test::TestWindowExt as _;
        cx.update(|cx| {
            let store = pane.read(cx).store.clone();
            store.update(cx, |s, cx| {
                s.update_prefs(|p| p.diff_layout = Some(layout), cx)
            });
        });
        expand(cx, handle, pane, "e1");
        toggle_wrap(cx, pane, "e1");
        let card = f32::from(diff_card_height(cx, handle, "e1"));
        let row = cx
            .update_window(handle, |_, window, _| {
                // The tallest text cell: the taller side of the pair.
                window
                    .find_all("source")
                    .iter()
                    .map(|s| f32::from(s.bounds().size.height))
                    .fold(0., f32::max)
            })
            .unwrap();
        (card, row)
    }

    // desktop-diff-view / Edit card wraps long lines on request
    #[gpui_kit::test]
    fn a_wrapped_edit_card_is_as_tall_as_its_wrapped_rows(cx: &mut gpui_kit::TestAppContext) {
        let long = "word ".repeat(80);
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", "", &format!("{long}\n"))])],
            Density::Comfortable,
        );
        let max = f32::from(cx.update(|cx| block_max(Density::Comfortable, cx)));
        let code = cx.update(|cx| f32::from(gpui_kit::component::Theme::global(cx).mono_font_size));
        let (card, row) = wrapped_card(cx, handle, &pane, crate::store::DiffLayout::Unified);
        let bar = 16. * 1.5;
        assert!(row > 2. * code * 1.6, "the line wraps: its row is {row}px");
        assert!(card < max, "{card}px, block {max}px");
        assert!(
            (card - (row + bar)).abs() < 1.5,
            "{card}px for a {row}px row and a {bar}px bar"
        );
    }

    // desktop-diff-view / Edit card wraps long lines on request (split)
    #[gpui_kit::test]
    fn a_wrapped_split_edit_card_is_as_tall_as_its_wrapped_rows(cx: &mut gpui_kit::TestAppContext) {
        let long = "word ".repeat(80);
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", "x\n", &format!("{long}\n"))])],
            Density::Comfortable,
        );
        let (card, row) = wrapped_card(cx, handle, &pane, crate::store::DiffLayout::Split);
        let bar = 16. * 1.5;
        assert!(
            (card - (row + bar)).abs() < 1.5,
            "{card}px for a {row}px row and a {bar}px bar"
        );
    }

    // A long wrapped diff stops at the block and scrolls in it.
    #[gpui_kit::test]
    fn a_long_wrapped_edit_card_stops_at_the_block(cx: &mut gpui_kit::TestAppContext) {
        let long = "word ".repeat(80);
        let new: String = (0..60).map(|n| format!("{n} {long}\n")).collect();
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", "x\n", &new)])],
            Density::Comfortable,
        );
        expand(cx, handle, &pane, "e1");
        toggle_wrap(cx, &pane, "e1");
        let max = cx.update(|cx| block_max(Density::Comfortable, cx));
        assert_eq!(diff_card_height(cx, handle, "e1"), max);
    }

    // desktop-diff-view / Edit card wraps long lines on request
    #[gpui_kit::test]
    fn wrapping_an_edit_card_with_short_lines_keeps_its_height(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", "a\nb\n", "a\nc\n")])],
            Density::Comfortable,
        );
        expand(cx, handle, &pane, "e1");
        let unwrapped = diff_card_height(cx, handle, "e1");
        toggle_wrap(cx, &pane, "e1");
        assert_eq!(diff_card_height(cx, handle, "e1"), unwrapped);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("diff-footer").is_some(), "the footer");
    }

    // appearance / Code size: an edit card's code follows the code size only,
    // not the interface size, like the other tool cards
    #[gpui_kit::test]
    fn edit_card_code_ignores_the_interface_size(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", "a\nb\nc\n", "a\nB\nc\n")])],
            Density::Comfortable,
        );
        super::super::diff_view::probe::LINES.with(|l| *l.borrow_mut() = Some(("f0".into(), 3)));
        expand(cx, handle, &pane, "e1");
        let at_16 = diff_card_height(cx, handle, "e1");
        for rem in [12., 24., 32.] {
            cx.update(|cx| {
                gpui_kit::component::Theme::update(cx, |t| t.font_size = gpui_kit::px(rem))
            });
            assert_eq!(diff_card_height(cx, handle, "e1"), at_16, "interface {rem}");
        }
        // The rows are the code size's 1.6 lines, the same at any rem.
        let code = cx.update(|cx| f32::from(gpui_kit::component::Theme::global(cx).mono_font_size));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let (first, last) = (
            vcx.debug_bounds("diff-line-1").expect("first line"),
            vcx.debug_bounds("diff-line-3").expect("last line"),
        );
        let row = f32::from(last.bottom() - first.top()) / 4.;
        assert!(
            (row - code * 1.6).abs() < 1.,
            "a row is {row}px at code size {code}"
        );
    }

    // desktop-diff-view / Switch to split (an edit card fits the new layout)
    #[gpui_kit::test]
    fn split_layout_refits_the_card(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", "a\nb\nc\n", "a\nB\nc\n")])],
            Density::Comfortable,
        );
        let (unified, _) = card_and_line(cx, handle, &pane, "e1", "f0", 3, 3);
        cx.update(|cx| {
            let store = pane.read(cx).store.clone();
            store.update(cx, |s, cx| {
                s.update_prefs(
                    |p| p.diff_layout = Some(crate::store::DiffLayout::Split),
                    cx,
                )
            });
        });
        let (split, line) = card_and_line(cx, handle, &pane, "e1", "f0", 3, 3);
        // Split pairs the changed line: one row fewer, and still no gap.
        assert!(split.size.height < unified.size.height);
        let line = line.expect("the last line is drawn");
        let gap = f32::from(split.bottom() - line.bottom()).abs();
        assert!(gap < 1., "{gap}px between the last line and the card's end");
    }

    // desktop-diff-view / Layout (cards follow it; compact stays unified)
    #[gpui_kit::test]
    fn cards_follow_the_layout_but_compact_stays_unified(cx: &mut gpui_kit::TestAppContext) {
        for (density, mode) in [
            (Density::Comfortable, DiffMode::Split),
            (Density::Compact, DiffMode::Unified),
        ] {
            let (handle, pane) = open(cx, vec![edit("e1", &[("a.rs", "a\n", "b\n")])], density);
            cx.update(|cx| {
                let store = pane.read(cx).store.clone();
                store.update(cx, |s, cx| {
                    s.update_prefs(
                        |p| p.diff_layout = Some(crate::store::DiffLayout::Split),
                        cx,
                    )
                });
            });
            expand(cx, handle, &pane, "e1");
            cx.update(|cx| {
                let card = pane.read(cx).diff_cards.get("e1").unwrap().state.clone();
                assert_eq!(card.read(cx).mode(), mode);
            });
        }
    }
}

#[cfg(test)]
mod tool_card_tests {
    use gpui_kit::AppContext as _;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::{Value, json};

    use super::super::session_pane::{SessionPane, open_pane_for_test};
    use crate::session::SessionView;
    use crate::session::result_view::ResultView;

    /// A session with one completed tool call `t1`.
    fn with_call(title: &str, kind: &str, status: &str, input: Value, output: &str) -> SessionView {
        let mut view = SessionView::new("test-agent", "s", "/w", "cards");
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": { "type": "text", "text": "go" } }),
        );
        view.apply(&json!({ "sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": title, "kind": kind, "status": status, "rawInput": input,
            "content": [{ "type": "content", "content": { "type": "text", "text": output } }] }));
        // A running turn shows its work group open.
        view.phase = "running".into();
        view
    }

    fn open(
        cx: &mut gpui_kit::TestAppContext,
        view: SessionView,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<SessionPane>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let (handle, pane) =
            open_pane_for_test(cx, crate::store::automations::schedule_ui_fixture(), view);
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        (handle, pane)
    }

    fn expand(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        pane: &gpui_kit::Entity<SessionPane>,
        key: &str,
    ) {
        cx.update_window(handle, |_, window, cx| {
            pane.update(cx, |pane, cx| {
                pane.expanded.insert(key.to_owned());
                cx.notify();
            });
            window.render_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();
    }

    // A failed call of a tool without its own card keeps the generic card's
    // order, the arguments then the error, whose lines carry the stderr
    // gutter; collapsed, its row shows a line of the error. As text or as
    // the shell's envelope alike.
    #[gpui_kit::test]
    fn failed_generic_call_keeps_its_order(cx: &mut gpui_kit::TestAppContext) {
        for output in [
            "rate limited",
            r#"{"exit_code": 1, "stdout": "", "stderr": "rate limited"}"#,
        ] {
            let view = with_call("mcp_x_get", "other", "failed", json!({"id": "x"}), output);
            let (handle, pane) = open(cx, view);
            {
                let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
                assert!(vcx.debug_bounds("tool-preview-t1").is_some(), "{output}");
            }
            expand(cx, handle, &pane, "t1");
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            let args = vcx.debug_bounds("tool-args").expect("the parameters");
            let error = vcx.debug_bounds("tool-result").expect("the error");
            assert!(args.origin.y < error.origin.y, "parameters first");
            assert!(vcx.debug_bounds("tool-error-gutter").is_some(), "{output}");
        }
    }

    // A tool other than the shell whose result is the shell's envelope
    // (`{stdout, stderr, exit_code}`): the envelope as it came, as JSON.
    #[gpui_kit::test]
    fn envelope_result_of_another_tool_is_raw(cx: &mut gpui_kit::TestAppContext) {
        let view = with_call(
            "mcp_ci_run",
            "other",
            "completed",
            json!({"job": "test"}),
            r#"{"exit_code": 0, "stdout": "built", "stderr": "warning: x"}"#,
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tool-args").is_some());
        assert!(vcx.debug_bounds("tool-result").is_some());
        assert!(
            vcx.debug_bounds("shell-line-stdout").is_none(),
            "not the shell card"
        );
    }

    // A JSON result of a tool without its own card: a card attached to its
    // row like the tools with their own, headed by the arguments; its row
    // tells the result's size, and Copy takes the result as it came.
    #[gpui_kit::test]
    fn generic_json_result_is_an_attached_card(cx: &mut gpui_kit::TestAppContext) {
        let output = r#"{"ok": true, "count": 3}"#;
        let view = with_call(
            "mcp_x_status",
            "other",
            "completed",
            json!({"job": "build", "retries": 2}),
            output,
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("tool-card-t1").is_some(),
            "attached to its row"
        );
        assert!(vcx.debug_bounds("tool-meta-t1").is_some());
        let args = vcx.debug_bounds("tool-args").expect("the parameters");
        let result = vcx.debug_bounds("tool-result").expect("the result");
        assert!(args.origin.y < result.origin.y, "parameters first");
        let copy = vcx.debug_bounds("tool-copy").expect("the copy button");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|i| i.text());
        assert_eq!(copied.as_deref(), Some(output));
    }

    // desktop-tool-results / Two files with matches and context
    #[gpui_kit::test]
    fn search_hits_render_grouped(cx: &mut gpui_kit::TestAppContext) {
        let text =
            "src/a.rs\n10-fn f() {\n11:    foo();\n12-}\n\nsrc/b.rs\n3:foo\n(2 files, 2 matches)";
        let view = with_call(
            "Search text",
            "search",
            "completed",
            json!({"pattern": "foo", "fixed_strings": true}),
            text,
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("search-hits").is_some());
        assert!(vcx.debug_bounds("search-file-0").is_some());
        assert!(vcx.debug_bounds("search-file-1").is_some());
        let summary = vcx.debug_bounds("search-summary").expect("the summary");
        // No heading: the row names the pattern and the path; the options
        // are words in the footer.
        assert!(vcx.debug_bounds("search-pattern").is_none());
        assert!(vcx.debug_bounds("search-options").is_none());
        let hits = vcx.debug_bounds("search-hits").expect("the hits");
        assert!(
            summary.origin.y > hits.origin.y,
            "the footer under the hits"
        );
        let copy = vcx
            .debug_bounds("search-copy-pattern")
            .expect("Copy pattern in the footer");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|i| i.text());
        assert_eq!(copied.as_deref(), Some("foo"));
    }

    // What a search asked for besides its row's pattern and path, as words.
    #[test]
    fn search_options_are_words_without_the_pattern_or_path() {
        let view = with_call(
            "Search text",
            "search",
            "completed",
            json!({ "pattern": "zoom|scale", "path": "web/ui/src/a.ts",
                "case_insensitive": true, "before_context": 2, "after_context": 2,
                "max_results": 15 }),
            "src/a.ts\n3:zoom\n(1 file, 1 match)",
        );
        let c = view
            .items
            .iter()
            .find_map(|item| match &item.kind {
                super::ItemKind::Work(entries) => entries.iter().find_map(|e| match e {
                    super::WorkEntry::Tool(call) => Some(call.clone()),
                    _ => None,
                }),
                _ => None,
            })
            .expect("the call");
        let (query, options) = super::tool_cards::search_options(&c);
        assert_eq!(query.as_deref(), Some("zoom|scale"));
        assert_eq!(options, ["ignore case", "±2 lines", "max 15"]);
    }

    // A cut search is not a problem: the footer says "truncated" only to
    // developers; the summary text never carries it.
    #[test]
    fn truncated_is_said_only_in_developer_mode() {
        let ResultView::Search(search) = ResultView::of(
            "search_text",
            "search",
            false,
            "src/a.rs\n3:foo\n(1 file, 1 matches, truncated)",
        ) else {
            panic!("a search");
        };
        assert!(search.truncated);
        assert_eq!(search.summary.as_deref(), Some("1 file, 1 matches"));
        let options = ["max 1".to_owned()];
        assert_eq!(
            super::tool_cards::search_said(&search, &options, false),
            "1 file, 1 matches · max 1"
        );
        assert_eq!(
            super::tool_cards::search_said(&search, &options, true),
            "1 file, 1 matches · truncated · max 1"
        );
    }

    #[gpui_kit::test]
    fn index_renders_an_outline_card(cx: &mut gpui_kit::TestAppContext) {
        let text = "path: /w/src/a.rs\nlanguage: rust\n\nimports:\n  - use std::fmt [1]\n\n\
                    types:\n  - pub struct A { [3-6]\n    - x: u8 [4]\n\n\
                    tests:\n  - fn t() [10-12]\n";
        let view = with_call(
            "index",
            "other",
            "completed",
            json!({"path": "src/a.rs"}),
            text,
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("tool-card-t1").is_some(),
            "attached to its row"
        );
        assert!(
            vcx.debug_bounds("tool-args").is_none(),
            "no parameters table"
        );
        assert!(
            vcx.debug_bounds("outline-path").is_none(),
            "the row names the file"
        );
        assert!(vcx.debug_bounds("outline-summary").is_some());
        for selector in [
            "outline-section-imports",
            "outline-section-types",
            "outline-section-tests",
        ] {
            assert!(vcx.debug_bounds(selector).is_some(), "{selector}");
        }
        // Imports and tests start folded; the rest open.
        assert!(vcx.debug_bounds("outline-items-types").is_some());
        assert!(vcx.debug_bounds("outline-items-imports").is_none());
        assert!(vcx.debug_bounds("outline-items-tests").is_none());
        // Opening a folded one and folding an open one.
        expand(cx, handle, &pane, "outline:t1:imports");
        expand(cx, handle, &pane, "outline:t1:types");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("outline-items-imports").is_some());
        assert!(vcx.debug_bounds("outline-items-types").is_none());
    }

    #[test]
    fn glob_paths_group_under_the_patterns_folder() {
        use super::tool_cards::group_paths;
        use crate::session::result_view::{PathEntry, PathsView};
        let list = |paths: &[&str]| PathsView {
            entries: paths
                .iter()
                .map(|p| PathEntry {
                    path: (*p).into(),
                    depth: 0,
                    dir: false,
                })
                .collect(),
            ..Default::default()
        };
        let names = |g: &super::tool_cards::PathGroup| -> Vec<String> {
            g.names.iter().map(|(n, _, _)| n.clone()).collect()
        };
        let files = list(&[
            "src/ui/start.rs",
            "src/ui/view/cards.rs",
            "src/ui/Kit.rs",
            "src/ui/mermaid/svg.rs",
            "src/ui/mermaid/paint.rs",
        ]);
        let (base, groups) = group_paths(&files, Some("src/ui/**/*.rs"));
        assert_eq!(base, "src/ui/");
        let dirs: Vec<&str> = groups.iter().map(|g| g.dir.as_str()).collect();
        assert_eq!(
            dirs,
            ["", "mermaid", "view"],
            "own files first, then folders"
        );
        assert_eq!(
            names(&groups[0]),
            ["Kit.rs", "start.rs"],
            "by name, any case"
        );
        assert_eq!(names(&groups[1]), ["paint.rs", "svg.rs"]);
        // The tool's path is kept for the tooltip.
        assert_eq!(groups[1].names[0].2, "src/ui/mermaid/paint.rs");

        // A pattern without a fixed folder: the folder all paths share.
        let (base, groups) = group_paths(&files, Some("**/*.rs"));
        assert_eq!(base, "src/ui/");
        assert_eq!(groups.len(), 3);
        // A fixed folder some paths are not in: the shared one.
        let mixed = list(&["src/a.rs", "tests/b.rs"]);
        let (base, groups) = group_paths(&mixed, Some("src/**"));
        assert_eq!(base, "");
        assert_eq!(groups.len(), 2);
        // Nothing shared.
        let (base, _) = group_paths(&list(&["a.rs", "b.rs"]), None);
        assert_eq!(base, "");
    }

    #[test]
    fn ls_folders_start_folded_and_open_one_by_one() {
        use super::tool_cards::visible_tree;
        use crate::session::result_view::{PathEntry, PathsView};
        let entry = |depth, path: &str, dir| PathEntry {
            path: path.into(),
            depth,
            dir,
        };
        let tree = PathsView {
            root: Some("/w/".into()),
            entries: vec![
                entry(0, "assets", true),
                entry(1, "brand", true),
                entry(2, "a.svg", false),
                entry(2, "b.svg", false),
                entry(1, "themes", true),
                entry(2, "kit", true),
                entry(3, "one.json", false),
                entry(2, "x.json", false),
                entry(0, "README.md", false),
            ],
            ..Default::default()
        };
        let keys = |opened: &[&str]| -> Vec<String> {
            visible_tree(&tree, |k| opened.contains(&k))
                .into_iter()
                .map(|r| r.key)
                .collect()
        };
        assert_eq!(keys(&[]), ["assets", "README.md"], "folders start folded");
        assert_eq!(
            keys(&["assets"]),
            ["assets", "assets/brand", "assets/themes", "README.md"]
        );
        assert_eq!(
            keys(&["assets", "assets/themes"]),
            [
                "assets",
                "assets/brand",
                "assets/themes",
                "assets/themes/kit",
                "assets/themes/x.json",
                "README.md"
            ]
        );
        // An opened folder inside a folded one stays hidden.
        assert_eq!(keys(&["assets/themes"]), ["assets", "README.md"]);
        // Counts are of entries directly in the folder.
        let rows = visible_tree(&tree, |_| true);
        assert_eq!(rows.len(), 9);
        let themes = rows.iter().find(|r| r.key == "assets/themes").unwrap();
        assert_eq!(themes.children, 2, "kit and x.json, not one.json");
        assert!(themes.open);
        // Files are never open.
        assert!(rows.iter().all(|r| r.open == tree.entries[r.ix].dir));
    }

    #[gpui_kit::test]
    fn ls_tree_renders_attached(cx: &mut gpui_kit::TestAppContext) {
        let view = with_call(
            "ls",
            "other",
            "completed",
            json!({"path": "pkg"}),
            "/w/pkg/\n0 icons/\n1 a.png\n0 nfpm.yaml\n",
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("tool-card-t1").is_some(),
            "attached to its row"
        );
        assert!(
            vcx.debug_bounds("tool-args").is_none(),
            "no parameters table"
        );
        assert!(vcx.debug_bounds("path-list").is_some());
        assert!(vcx.debug_bounds("path-summary").is_some());
        // Folders start folded; a click opens one.
        assert!(vcx.debug_bounds("ls-icons").is_some());
        assert!(vcx.debug_bounds("ls-nfpm.yaml").is_some());
        assert!(vcx.debug_bounds("ls-icons/a.png").is_none());
        expand(cx, handle, &pane, "ls:t1:icons");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("ls-icons/a.png").is_some());
    }

    // desktop-tool-results / glob result
    #[gpui_kit::test]
    fn glob_result_renders_icons(cx: &mut gpui_kit::TestAppContext) {
        let view = with_call(
            "Find files",
            "search",
            "completed",
            json!({"pattern": "**/*.rs"}),
            "src/a.rs\nsrc/ui/b.rs\n(2 matches)",
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("path-list").is_some());
        assert!(
            vcx.debug_bounds("tool-args").is_none(),
            "no parameters table"
        );
        assert!(
            vcx.debug_bounds("path-group-").is_some(),
            "the base folder's files"
        );
        assert!(vcx.debug_bounds("path-group-ui").is_some());
        assert!(vcx.debug_bounds("path-summary").is_some());
        assert_eq!(
            super::tool_cards::file_icon("src/a.rs", false),
            gpui_kit::assets::IconName::FileCode
        );
        assert_eq!(
            super::tool_cards::file_icon("src/", true),
            gpui_kit::assets::IconName::Folder
        );
    }

    // desktop-tool-results / git diff output
    #[gpui_kit::test]
    fn git_diff_output_renders_diff(cx: &mut gpui_kit::TestAppContext) {
        let text = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,2 @@\n fn a() {}\n-let x = 1;\n+let x = 2;\n";
        let view = with_call("Run git", "other", "completed", json!({"c": "d"}), text);
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        cx.update(|cx| assert!(pane.read(cx).diff_cards.contains_key("t1")));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("diff-card-t1").is_some());
    }

    fn shell(exit: i64, stdout: &str, stderr: &str, input: Value) -> SessionView {
        let out = json!({"exit_code": exit, "stdout": stdout, "stderr": stderr}).to_string();
        with_call(
            "Run shell",
            "execute",
            if exit == 0 { "completed" } else { "failed" },
            input,
            &out,
        )
    }

    // desktop-tool-results / Failed command, Successful command
    #[gpui_kit::test]
    fn failed_command(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = open(cx, shell(101, "", "boom", json!({"command": "cargo test"})));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tool-exit-t1").is_some());
        drop(vcx);
        let (handle, _pane) = open(cx, shell(0, "ok", "", json!({"command": "true"})));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tool-exit-t1").is_none());
    }

    // desktop-tool-results / Failed build preview
    #[gpui_kit::test]
    fn failed_build_preview_row(cx: &mut gpui_kit::TestAppContext) {
        let view = shell(
            101,
            "",
            "Compiling\nerror: could not compile querymt-gpui\n",
            json!({"command": "cargo build"}),
        );
        let (handle, pane) = open(cx, view);
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(vcx.debug_bounds("tool-preview-t1").is_some());
        }
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("tool-preview-t1").is_none(),
            "only when collapsed"
        );
    }

    // desktop-tool-results / Copy the command, Copy shell output
    #[gpui_kit::test]
    fn copy_the_command(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            shell(
                0,
                "a\nb",
                "c",
                json!({"command": "cargo test -p querymt-gpui"}),
            ),
        );
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let copy = vcx.debug_bounds("shell-command-copy").expect("the button");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|i| i.text());
        assert_eq!(copied.as_deref(), Some("cargo test -p querymt-gpui"));
        let out = vcx.debug_bounds("shell-copy").expect("the footer button");
        vcx.simulate_click(out.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|i| i.text());
        assert_eq!(copied.as_deref(), Some("a\nb\nc"));
        assert!(vcx.debug_bounds("shell-footer").is_some());
        assert!(vcx.debug_bounds("stderr-gutter").is_some());
        assert!(vcx.debug_bounds("shell-line-stdout").is_some());
        assert!(vcx.debug_bounds("shell-workdir").is_none());
    }

    // A truncated result names the file with the full output below the card.
    #[gpui_kit::test]
    fn truncation_notice_below_shell_output(cx: &mut gpui_kit::TestAppContext) {
        let envelope = json!({"exit_code": 0, "stdout": "a\nb\n", "stderr": ""}).to_string();
        let out = format!(
            "{envelope}\n\n[Output truncated: showing last 2 lines / 3 bytes of 9 lines / 20 bytes total. Full output saved to: /tmp/qmt-tool-outputs/s/c.txt]"
        );
        let view = with_call(
            "Run shell",
            "execute",
            "completed",
            json!({"command": "seq 9"}),
            &out,
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let output = vcx.debug_bounds("shell-footer").expect("the shell output");
        let notes = vcx.debug_bounds("shell-notes").expect("the notice");
        assert!(
            notes.top() >= output.bottom(),
            "the notice is below the output"
        );
        drop(vcx);
        let (handle, pane) = open(cx, shell(0, "ok", "", json!({"command": "true"})));
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("shell-notes").is_none());
    }

    // desktop-tool-results / Different working directory
    #[gpui_kit::test]
    fn different_working_directory(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            shell(
                0,
                "ok",
                "",
                json!({"command": "ls", "workdir": "crates/querymt-gpui"}),
            ),
        );
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("shell-workdir").is_some());
    }

    // desktop-tool-results / Long test output
    #[gpui_kit::test]
    fn long_test_output(cx: &mut gpui_kit::TestAppContext) {
        let stdout = (1..=300)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (handle, pane) = open(cx, shell(0, &stdout, "", json!({"command": "cargo test"})));
        expand(cx, handle, &pane, "t1");
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            let earlier = vcx.debug_bounds("shell-earlier").expect("the control");
            vcx.simulate_click(earlier.center(), gpui_kit::Modifiers::none());
        }
        cx.update(|cx| assert!(pane.read(cx).expanded.contains(&super::more_key("t1"))));
    }

    // desktop-tool-results / Coloured error word
    #[test]
    fn coloured_error_word_renders_red() {
        use crate::session::ansi::StyledText;
        let p = crate::theme::Palette::dark();
        let text = StyledText::parse("\x1b[31merror\x1b[0m: failed");
        let (_, style) = &text.runs[0];
        let shown = super::tool_cards::ansi_color(style.fg.unwrap(), &p);
        assert_eq!(shown, p.danger);
    }

    // desktop-tool-results / Literal query highlighted
    #[test]
    fn literal_query_highlighted() {
        let mut call = crate::session::ToolCall::new("t1");
        call.set_input(Some(json!({"pattern": "foo", "fixed_strings": true})));
        let query = super::tool_cards::literal_query(&call).expect("a literal");
        assert_eq!((query.text.as_str(), query.insensitive), ("foo", false));
        assert_eq!(
            super::tool_cards::occurrences("    foo(); foo();", "foo", false),
            vec![4..7, 11..14]
        );
        call.set_input(Some(json!({"pattern": "fo+"})));
        assert_eq!(super::tool_cards::literal_query(&call), None);
        // A case-insensitive literal marks every case of it.
        call.set_input(Some(json!({"pattern": "foo", "case_insensitive": true})));
        let query = super::tool_cards::literal_query(&call).expect("a literal");
        assert!(query.insensitive);
        assert_eq!(
            super::tool_cards::occurrences("Foo(); fOO; foo", "foo", true),
            vec![0..3, 7..10, 12..15]
        );
    }

    #[test]
    fn regex_search_marks_what_matched() {
        use super::tool_cards::HitMarker;
        let mut call = crate::session::ToolCall::new("t1");
        call.set_input(Some(json!({"pattern": r#"5-hour|resets in|"Weekly""#})));
        let marker = HitMarker::of(&call).expect("a regex");
        assert_eq!(
            marker.ranges(r#""five_hour" => "5-hour".into(), "Weekly""#),
            vec![16..22, 32..40]
        );
        call.set_input(Some(json!({"pattern": "foo", "word_match": true, "case_insensitive": true, "fixed_strings": false, "include": "*.rs", "x": "fo."})));
        // A literal stays a literal.
        assert!(matches!(HitMarker::of(&call), Some(HitMarker::Literal(_))));
        call.set_input(Some(
            json!({"pattern": "fo+", "word_match": true, "case_insensitive": true}),
        ));
        let marker = HitMarker::of(&call).unwrap();
        assert_eq!(marker.ranges("FOO food foo"), vec![0..3, 9..12]);
        // Not this regex dialect: no marks rather than wrong ones.
        call.set_input(Some(json!({"pattern": "(?<=a)b"})));
        assert!(HitMarker::of(&call).is_none());
    }

    #[test]
    fn search_paths_and_indent() {
        use super::tool_cards::{common_indent, hit_path};
        let mut call = crate::session::ToolCall::new("t1");
        call.set_input(Some(json!({"pattern": "x", "path": "crates"})));
        assert_eq!(
            hit_path("gpui/src/a.rs", &call, "/w"),
            "crates/gpui/src/a.rs"
        );
        call.set_input(Some(json!({"pattern": "x", "path": "/w/crates/"})));
        assert_eq!(hit_path("a.rs", &call, "/w"), "crates/a.rs");
        // A searched file is printed from the working directory.
        call.set_input(Some(json!({"pattern": "x", "path": "src/a.rs"})));
        assert_eq!(hit_path("src/a.rs", &call, "/w"), "src/a.rs");
        call.set_input(Some(json!({"pattern": "x", "path": "."})));
        assert_eq!(hit_path("src/a.rs", &call, "/w"), "src/a.rs");

        assert_eq!(
            common_indent(&["        a", "            b", "", "        c"]),
            8
        );
        assert_eq!(common_indent(&["\t\ta", "\t b"]), 1);
        assert_eq!(common_indent(&["a", "  b"]), 0);
        assert_eq!(common_indent(&[]), 0);
    }

    fn reply(command: &str, arguments: &str, text: &str, code: Option<&str>) -> SessionView {
        let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
        let mut querymt = json!({ "slashCommand": {
            "name": command, "arguments": arguments, "source": "builtin", "effect": "action" } });
        if let Some(code) = code {
            querymt["slashCommandError"] = json!(code);
        }
        view.apply(&json!({ "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text }, "_meta": { "querymt": querymt } }));
        view
    }

    fn workspace(branch: &str, lifecycle: &str) -> Value {
        json!({ "workspace_id": branch, "project": "querymt", "checkout_path": "/w/x",
            "branch": branch, "lifecycle": lifecycle, "baseline_mode": null,
            "baseline_commit": null, "owner_session_id": "0123456789abcdef",
            "parent_session_id": null, "parent_workspace_id": null,
            "delegation_id": null, "delegation_batch_id": null })
    }

    // desktop-worktree-replies / Two workspaces
    #[gpui_kit::test]
    fn two_workspaces_table(cx: &mut gpui_kit::TestAppContext) {
        let text =
            json!({ "workspaces": [workspace("qmt/a", "ready"), workspace("qmt/b", "archived")] });
        let (handle, _pane) = open(cx, reply("worktree", "list", &text.to_string(), None));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("worktree-table").is_some());
    }

    // desktop-worktree-replies / Refused command keeps its message
    #[gpui_kit::test]
    fn refused_command_keeps_its_message(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = open(
            cx,
            reply(
                "worktree",
                "archive",
                "Owner is busy.",
                Some("owner_active"),
            ),
        );
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("command-failed").is_some());
        assert!(vcx.debug_bounds("command-output").is_some());
        assert!(vcx.debug_bounds("worktree-table").is_none());
        assert!(vcx.debug_bounds("worktree-status").is_none());
    }

    // desktop-worktree-replies / Copy a status card
    #[gpui_kit::test]
    fn copy_a_status_card(cx: &mut gpui_kit::TestAppContext) {
        let mut status = workspace("qmt/a", "ready");
        status.as_object_mut().unwrap().extend(
            json!({ "checkout_exists": true, "registered": true, "branch_head": "0123456789",
                "uncommitted": ["a.rs"], "untracked": [], "ignored": [],
                "unique_commit_count": 1, "dirty": true, "clean_for_removal": false })
            .as_object()
            .unwrap()
            .clone(),
        );
        let text = status.to_string();
        let (handle, _pane) = open(cx, reply("worktree", "status", &text, None));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("worktree-status").is_some());
        assert!(vcx.debug_bounds("worktree-uncommitted").is_some());
        assert!(vcx.debug_bounds("worktree-untracked").is_none());
        let name = vcx.debug_bounds("command-name").expect("the row");
        vcx.simulate_mouse_move(name.center(), None, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
        let copy = vcx.debug_bounds("command-copy").expect("the copy button");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|i| i.text());
        let want = serde_json::to_string_pretty(&status).unwrap();
        assert_eq!(copied.as_deref(), Some(want.as_str()));
    }

    // slash-commands / JSON reply of another command is coloured
    #[gpui_kit::test]
    fn json_reply_of_another_command_is_coloured(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(cx, reply("frob", "", r#"{"done": true}"#, None));
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(vcx.debug_bounds("command-output").is_some());
        }
        cx.update(|cx| match &pane.read(cx).view(cx).unwrap().items[0].kind {
            crate::session::ItemKind::Command { reply, output, .. } => {
                assert!(matches!(
                    reply.as_deref(),
                    Some(crate::session::worktree_reply::WorktreeReply::Json(_))
                ));
                assert_eq!(output, "{\n  \"done\": true\n}");
            }
            _ => panic!("a command row"),
        });
    }

    // desktop-tool-results / Mixed arguments
    #[gpui_kit::test]
    fn mixed_arguments_rows(cx: &mut gpui_kit::TestAppContext) {
        let input = json!({"query": "foo", "limit": 5, "body": "line 1\nline 2", "filter": {"state": "open"}});
        let view = with_call("mcp_x_search", "other", "completed", input, "Done.");
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(vcx.debug_bounds("tool-args").is_some());
        }
        cx.update(|cx| {
            let view = pane.read(cx).view(cx).unwrap();
            let call = view
                .truncated_tool("t1")
                .unwrap_or_else(|| panic!("the call"));
            let labels: Vec<_> = call.args().rows.iter().map(|r| r.label.as_str()).collect();
            assert_eq!(labels, ["Query", "Limit", "Body", "Filter"]);
        });
    }

    // desktop-tool-results / Successful command
    #[gpui_kit::test]
    fn successful_command(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = open(cx, shell(0, "ok", "", json!({"command": "true"})));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tool-exit-t1").is_none());
    }

    // desktop-tool-results / Warnings on stderr of a successful command
    #[gpui_kit::test]
    fn warnings_on_stderr_of_a_successful_command(cx: &mut gpui_kit::TestAppContext) {
        let view = shell(
            0,
            "built",
            "warning: unused variable",
            json!({"command": "cargo build"}),
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("shell-line-stdout").is_some());
        assert!(vcx.debug_bounds("shell-line-stderr").is_some());
        assert!(vcx.debug_bounds("stderr-gutter").is_some());
    }

    // desktop-tool-results / Failed command keeps stdout readable
    #[gpui_kit::test]
    fn failed_command_keeps_stdout_readable(cx: &mut gpui_kit::TestAppContext) {
        let view = shell(1, "step 1 ok", "step 2 failed", json!({"command": "make"}));
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        // Stdout is drawn as a line of its own; only stderr has the mark.
        assert!(vcx.debug_bounds("shell-line-stdout").is_some());
        assert!(vcx.debug_bounds("stderr-gutter").is_some());
    }

    // desktop-tool-results / Copy shell output
    #[gpui_kit::test]
    fn copy_shell_output_button(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(cx, shell(0, "a\nb", "c", json!({"command": "x"})));
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let copy = vcx.debug_bounds("shell-copy").expect("the footer button");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|i| i.text());
        assert_eq!(copied.as_deref(), Some("a\nb\nc"));
    }

    /// Drag over the card's text from the left of the line `above` lines over
    /// `line` to its right end, and the text selected afterwards.
    fn drag_over(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        line: &'static str,
        above: usize,
    ) -> String {
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let b = vcx.debug_bounds(line).expect("the line");
        let y = b.center().y;
        let from = gpui_kit::point(
            b.left() + gpui_kit::px(1.),
            y - b.size.height * above as f32,
        );
        let to = gpui_kit::point(b.right() - gpui_kit::px(1.), y);
        vcx.simulate_mouse_down(
            from,
            gpui_kit::MouseButton::Left,
            gpui_kit::Modifiers::none(),
        );
        vcx.simulate_mouse_move(
            to,
            Some(gpui_kit::MouseButton::Left),
            gpui_kit::Modifiers::none(),
        );
        vcx.simulate_mouse_up(to, gpui_kit::MouseButton::Left, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| {
            window.refresh();
            window.render_frame(cx);
        });
        vcx.update(gpui_kit::base::TextSelection::selected_text)
    }

    /// The text selected by a drag from `start` inside the top left of the
    /// block `from` to `end` inside the bottom left of the block `to`. A
    /// drag must touch text at one end at least to select anything.
    fn drag_region(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        (from, start): (&'static str, (f32, f32)),
        (to, end): (&'static str, (f32, f32)),
    ) -> String {
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let (a, b) = (
            vcx.debug_bounds(from).expect("the first block"),
            vcx.debug_bounds(to).expect("the last block"),
        );
        let start = gpui_kit::point(
            a.left() + gpui_kit::px(start.0),
            a.top() + gpui_kit::px(start.1),
        );
        let end = gpui_kit::point(
            b.left() + gpui_kit::px(end.0),
            b.bottom() - gpui_kit::px(end.1),
        );
        vcx.simulate_mouse_down(
            start,
            gpui_kit::MouseButton::Left,
            gpui_kit::Modifiers::none(),
        );
        vcx.simulate_mouse_move(
            end,
            Some(gpui_kit::MouseButton::Left),
            gpui_kit::Modifiers::none(),
        );
        vcx.simulate_mouse_up(
            end,
            gpui_kit::MouseButton::Left,
            gpui_kit::Modifiers::none(),
        );
        vcx.update(|window, cx| {
            window.refresh();
            window.render_frame(cx);
        });
        vcx.update(gpui_kit::base::TextSelection::selected_text)
    }

    // Every kind of card's text can be selected and copied.
    #[gpui_kit::test]
    fn dragging_over_a_search_card_selects_its_paths_and_hits(cx: &mut gpui_kit::TestAppContext) {
        let text =
            "src/a.rs\n10-fn f() {\n11:    foo();\n12-}\n\nsrc/b.rs\n3:foo\n(2 files, 2 matches)";
        let view = with_call(
            "Search text",
            "search",
            "completed",
            json!({"pattern": "foo", "fixed_strings": true}),
            text,
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let selected = drag_region(
            cx,
            handle,
            ("search-hits", (1., 1.)),
            ("search-hits", (60., 6.)),
        );
        for part in ["src/a.rs", "foo();", "src/b.rs"] {
            assert!(selected.contains(part), "{part:?} in {selected:?}");
        }
        // In reading order, and without the line numbers.
        assert!(selected.find("src/a.rs") < selected.find("src/b.rs"));
        assert!(!selected.contains("11"), "{selected:?}");
    }

    #[gpui_kit::test]
    fn dragging_over_a_question_card_selects_the_questions(cx: &mut gpui_kit::TestAppContext) {
        let view = with_call(
            "question",
            "other",
            "failed",
            asked(),
            "Error: Provider error: User declined question",
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let selected = drag_region(
            cx,
            handle,
            ("question-card", (1., 1.)),
            ("question-option", (34., 9.)),
        );
        for part in [
            "Ship to staging first?",
            "Staging",
            "Run it there for a day.",
            "Who should hear about it?",
            "Chat",
        ] {
            assert!(selected.contains(part), "{part:?} in {selected:?}");
        }
        // As read: each question before its options, the first before the
        // second, a description after its option.
        let at = |part: &str| selected.find(part).expect(part);
        assert!(at("Ship to staging first?") < at("Staging"));
        assert!(at("Staging") < at("Run it there for a day."));
        assert!(at("Hold the release.") < at("Who should hear about it?"));
        assert!(at("Who should hear about it?") < at("Email"));
    }

    #[gpui_kit::test]
    fn dragging_over_a_paths_card_selects_the_names(cx: &mut gpui_kit::TestAppContext) {
        let view = with_call(
            "Find files",
            "search",
            "completed",
            json!({"pattern": "**/*.rs"}),
            "src/a.rs\nsrc/ui/b.rs\n(2 matches)",
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let selected = drag_region(
            cx,
            handle,
            ("path-group-", (22., 8.)),
            ("path-group-ui", (400., 8.)),
        );
        // The names in their rows, the folder's name between: as shown.
        assert_eq!(selected, "a.rs\nui/\nb.rs");
    }

    #[gpui_kit::test]
    fn dragging_over_a_generic_card_selects_parameters_and_result(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let view = with_call(
            "mcp_x_status",
            "other",
            "completed",
            json!({"job": "build"}),
            r#"{"ok": true, "count": 3}"#,
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let args = drag_region(
            cx,
            handle,
            ("tool-args", (1., 1.)),
            ("tool-args", (700., 6.)),
        );
        assert!(args.contains("build"), "{args:?}");
        let result = drag_region(
            cx,
            handle,
            ("tool-result", (1., 1.)),
            ("tool-result", (700., 14.)),
        );
        assert!(result.contains("count"), "{result:?}");
    }

    // A drag over shell output selects it, and across lines it is one
    // selection, stdout then stderr.
    #[gpui_kit::test]
    fn dragging_over_shell_output_selects_it(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            shell(
                0,
                "alpha beta\ngamma delta",
                "oops",
                json!({"command": "x"}),
            ),
        );
        expand(cx, handle, &pane, "t1");
        let one = drag_over(cx, handle, "shell-line-stdout", 0);
        assert_eq!(one, "gamma delta");
        let two = drag_over(cx, handle, "shell-line-stdout", 1);
        assert!(
            two.contains("alpha beta") && two.contains("gamma delta"),
            "{two:?}"
        );
    }

    // desktop-tool-results / Scrolling past a large search result
    #[gpui_kit::test]
    fn scrolling_past_a_large_search_result(cx: &mut gpui_kit::TestAppContext) {
        let hits = (1..=500)
            .map(|n| format!("{n}:let x = {n};"))
            .collect::<Vec<_>>()
            .join("\n");
        let text = format!("src/a.rs\n{hits}\n(1 file, 500 matches)");
        let view = with_call(
            "Search text",
            "search",
            "completed",
            json!({"pattern": "x"}),
            &text,
        );
        let (handle, pane) = open(cx, view);
        let parsed = ResultView::of_calls();
        expand(cx, handle, &pane, "t1");
        cx.update_window(handle, |_, window, cx| {
            for step in [-40., 40., -40., 40.] {
                pane.update(cx, |pane, _| {
                    pane.transcript.list.scroll_by(gpui_kit::px(step))
                });
                window.refresh();
                window.render_frame(cx);
            }
        })
        .unwrap();
        assert_eq!(
            ResultView::of_calls(),
            parsed,
            "parsed when it arrived, never again"
        );
    }

    const INTEGRATED: &str = "Integrated: commit 8c2d41a9e0 was created on branch \
        `feat/search-cache` (parent 9ab12cd3f1). The repository's pre-commit, \
        prepare-commit-msg and commit-msg hooks ran natively and could not be bypassed.\n\
        Changed paths:\n  src/cache.rs (added)\n  src/index.rs (modified)\n\
        The worktree was removed.";

    /// An acceptance of delegation `d1`, whose child session reported it.
    fn acceptance(status: &str, output: &str) -> SessionView {
        let mut view = with_call(
            "Run accept_delegation_result",
            "edit",
            status,
            json!({ "delegation_id": "d1", "result_commit": "4f1c9e27d0" }),
            output,
        );
        view.apply(
            &json!({ "sessionUpdate": "subagent_update", "sessionId": "child-1",
            "title": "coder", "description": "Add a cache to the search index",
            "state": { "state": "idle" },
            "_meta": { "querymt": { "delegationId": "d1" } } }),
        );
        // The update refreshed the header from the core: keep the turn
        // running, so its work group shows open.
        view.phase = "running".into();
        view
    }

    // An acceptance is no edit: its own label, and the delegation it merges.
    #[test]
    fn an_acceptance_is_named_by_what_it_does() {
        let view = acceptance("completed", INTEGRATED);
        let call = view
            .items
            .iter()
            .find_map(|item| match &item.kind {
                super::ItemKind::Work(entries) => entries.iter().find_map(|e| match e {
                    super::WorkEntry::Tool(call) => Some(call.clone()),
                    _ => None,
                }),
                _ => None,
            })
            .expect("the call");
        assert_eq!(super::tool_label(&call), "Accept result");
        assert_eq!(
            super::normalized_tool_name(&call),
            "accept_delegation_result"
        );
        assert!(super::has_own_card(&call));
        assert_eq!(super::tool_preview_raw(&call), "4f1c9e2");
        let delegation = view.delegations.get("d1").expect("the delegation");
        assert_eq!(delegation.agent.as_deref(), Some("coder"));
        assert_eq!(delegation.child_session, "child-1");
    }

    // The row names the delegate (a pill that opens its session) and the
    // outcome; the card shows the commit, the worktree and the files.
    #[gpui_kit::test]
    fn an_accepted_result_opens_as_its_merge(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(cx, acceptance("completed", INTEGRATED));
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(vcx.debug_bounds("accept-pill-t1").is_some(), "the delegate");
            assert!(vcx.debug_bounds("tool-meta-t1").is_some(), "the outcome");
            assert!(vcx.debug_bounds("tool-preview-t1").is_none());
        }
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tool-card-t1").is_some());
        assert!(vcx.debug_bounds("accept-outcome").is_some());
        assert!(vcx.debug_bounds("worktree-follow-up").is_some());
        assert!(vcx.debug_bounds("accept-footer").is_some());
        assert!(vcx.debug_bounds("tool-args").is_none(), "no generic card");
    }

    // A worktree that could not be removed: its status ends the outcome
    // line, and why is a one-line note under it that opens on a click.
    #[gpui_kit::test]
    fn a_failed_removal_is_a_note_that_opens(cx: &mut gpui_kit::TestAppContext) {
        let reason = "workspace 01b7 was archived but not removed: workspace 01b7 has \
                      unpreserved working state: untracked 3 (a.txt, b.txt, c.txt), ignored 1 \
                      (build.lock); commit, publish, or delete the listed files before removal";
        let text = INTEGRATED.replace(
            "The worktree was removed.",
            &format!(
                "The worktree was archived but not removed: {reason}. Remove it once the \
                 cause is fixed."
            ),
        );
        let (handle, pane) = open(cx, acceptance("completed", &text));
        expand(cx, handle, &pane, "t1");
        let (outcome, status, closed) = {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            (
                vcx.debug_bounds("accept-outcome").expect("the outcome"),
                vcx.debug_bounds("worktree-follow-up")
                    .expect("the worktree"),
                vcx.debug_bounds("card-note").expect("the note"),
            )
        };
        assert!(
            (status.center().y - outcome.center().y).abs() < outcome.size.height,
            "on the outcome line"
        );
        assert!(status.origin.x > outcome.origin.x, "at its end");
        assert!(closed.origin.y > outcome.origin.y, "the note under it");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        // Its copy button (on hover) copies the message as shown and leaves
        // it as it was.
        vcx.simulate_mouse_move(closed.center(), None, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
        let copy = vcx.debug_bounds("card-note-copy").expect("the copy button");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(
            copied.as_deref(),
            Some(
                "Not removed: the worktree has unpreserved working state: untracked 3 (a.txt, \
                 b.txt, c.txt), ignored 1 (build.lock); commit, publish, or delete the listed \
                 files before removal"
            )
        );
        let still = vcx.debug_bounds("card-note").expect("the note");
        assert_eq!(
            still.size.height, closed.size.height,
            "copy does not open it"
        );
        // The text opens it.
        vcx.simulate_click(
            gpui_kit::point(closed.origin.x + gpui_kit::px(40.), closed.center().y),
            gpui_kit::Modifiers::none(),
        );
        let open = vcx.debug_bounds("card-note").expect("the note");
        assert!(
            open.size.height > closed.size.height,
            "opens to its full text"
        );
    }

    // A search or file list that found nothing says so, with an icon, where
    // the results would be.
    #[gpui_kit::test]
    fn empty_results_say_nothing_was_found(cx: &mut gpui_kit::TestAppContext) {
        for (title, kind, input, output) in [
            (
                "Search text",
                "search",
                json!({ "pattern": "no_such_name" }),
                "(0 files, 0 matches)",
            ),
            (
                "glob",
                "search",
                json!({ "pattern": "**/*.none" }),
                "(0 matches)",
            ),
            (
                "ls",
                "search",
                json!({ "path": "empty" }),
                "/w/empty/\n(0 entries)",
            ),
        ] {
            let view = with_call(title, kind, "completed", input, output);
            let (handle, pane) = open(cx, view);
            expand(cx, handle, &pane, "t1");
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(
                vcx.debug_bounds("tool-card-t1").is_some(),
                "{title}: a card"
            );
            assert!(
                vcx.debug_bounds("empty-state").is_some(),
                "{title}: says empty"
            );
        }
    }

    // A failed prompt: one card with the provider's words (no second red
    // line), its raw error behind Details, copies with and without it, and
    // Dismiss, which removes the card.
    #[gpui_kit::test]
    fn a_failed_prompt_is_a_card_with_its_details(cx: &mut gpui_kit::TestAppContext) {
        let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
        let prompt = vec![json!({ "type": "text", "text": "continue" })];
        view.prompt_optimistic("c1", &prompt);
        let raw = json!({ "code": -32010, "message": "Provider request failed", "data": {
            "category": "provider", "kind": "rate_limited", "message": "Too many requests.",
            "provider": "openai", "model": "gpt-x", "retryable": true } });
        let failure = crate::session::failure::PromptFailure::of(
            "Provider request failed",
            Some(&raw),
            prompt,
        );
        let summary = failure.summary();
        view.record_failure("c1", failure);
        view.prompt_failed("c1", &summary);
        let (handle, _pane) = open(cx, view);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("prompt-failure").is_some(), "the card");
        assert!(vcx.debug_bounds("failure-retry").is_some());
        assert!(
            vcx.debug_bounds("failure-details").is_none(),
            "details closed"
        );
        let toggle = vcx.debug_bounds("failure-details-toggle").expect("Details");
        vcx.simulate_click(toggle.center(), gpui_kit::Modifiers::none());
        assert!(
            vcx.debug_bounds("failure-details").is_some(),
            "details open"
        );
        let copy = vcx
            .debug_bounds("failure-copy-details")
            .expect("copy with details");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx
            .read_from_clipboard()
            .and_then(|i| i.text())
            .unwrap_or_default();
        assert!(
            copied.starts_with("Provider is rate limiting requests\nOpenAI: Too many requests.")
        );
        assert!(copied.contains("Technical details:") && copied.contains("-32010"));
        let dismiss = vcx.debug_bounds("failure-dismiss").expect("Dismiss");
        vcx.simulate_click(dismiss.center(), gpui_kit::Modifiers::none());
        assert!(vcx.debug_bounds("prompt-failure").is_none(), "dismissed");
    }

    // The usual failure: the agent echoed the prompt, then the provider
    // refused it. The card (with Retry) still shows, not the plain note.
    #[gpui_kit::test]
    fn a_prompt_failed_after_its_echo_has_its_card(cx: &mut gpui_kit::TestAppContext) {
        let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
        let prompt = vec![json!({ "type": "text", "text": "continue" })];
        view.prompt_optimistic("c1", &prompt);
        view.state_update(&json!({ "sessionId": "s", "state": "running", "runId": "r1" }));
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "m1",
            "content": { "type": "text", "text": "continue" },
            "_meta": { "querymt": { "client_prompt_id": "c1", "runId": "r1" } } }),
        );
        let raw = json!({ "code": -32010, "message": "Provider request failed", "data": {
            "category": "provider", "kind": "rate_limited", "message": "Too many requests.",
            "provider": "openai", "retryable": true } });
        let failure = crate::session::failure::PromptFailure::of(
            "Provider request failed",
            Some(&raw),
            prompt,
        );
        let summary = failure.summary();
        view.record_failure("c1", failure);
        view.prompt_failed("c1", &summary);
        assert!(
            view.items
                .iter()
                .any(|i| matches!(i.kind, crate::session::ItemKind::Failure { .. })),
            "a failure row: {:?}",
            view.items.iter().map(|i| &i.key).collect::<Vec<_>>()
        );
        let (handle, pane) = open(cx, view);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("prompt-failure").is_some(), "the card");
        let retry = vcx.debug_bounds("failure-retry").expect("with Retry");
        // Not connected (the test has no agent): Retry keeps the card and
        // says why nothing was sent.
        vcx.simulate_click(retry.center(), gpui_kit::Modifiers::none());
        assert!(
            vcx.debug_bounds("prompt-failure").is_some(),
            "the card stays"
        );
        let notices: Vec<String> = vcx.update(|_, cx| {
            pane.read(cx)
                .view(cx)
                .expect("a session")
                .items
                .iter()
                .filter_map(|i| match &i.kind {
                    crate::session::ItemKind::Notice { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect()
        });
        assert_eq!(notices, ["The agent is not connected."]);
    }

    fn asked() -> serde_json::Value {
        json!({ "questions": [
            { "header": "Deploy", "question": "Ship to staging first?", "options": [
                { "label": "Staging", "description": "Run it there for a day." },
                { "label": "Production", "description": "Go straight to users." },
                { "label": "Wait", "description": "Hold the release." } ] },
            { "header": "Notify", "question": "Who should hear about it?", "multiple": true,
              "options": [ { "label": "Email", "description": "The release list." },
                           { "label": "Chat", "description": "The team channel." } ] }
        ]})
    }

    // A collapsed work group warns about what its rows warn about: a
    // refused acceptance, not a declined question (both fail the call).
    #[gpui_kit::test]
    fn a_collapsed_group_counts_what_its_rows_warn_about(cx: &mut gpui_kit::TestAppContext) {
        let mut declined = with_call(
            "question",
            "other",
            "failed",
            asked(),
            "Error: Provider error: User declined question",
        );
        // A finished turn: its work group is collapsed.
        declined.phase = "idle".into();
        let (handle, _pane) = open(cx, declined);
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(
                vcx.debug_bounds("work-attention").is_none(),
                "a decline is no warning"
            );
        }
        let mut refused = with_call(
            "Run accept_delegation_result",
            "edit",
            "completed",
            json!({ "delegation_id": "d1", "result_commit": "4f1c9e27d0" }),
            "ACTION NEEDED: Conflict: the result overlaps edits already on the current \
             branch in: src/index.rs. Nothing was changed.",
        );
        refused.phase = "idle".into();
        let (handle, _pane) = open(cx, refused);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("work-attention").is_some(),
            "a refusal warns"
        );
    }

    // Answered questions: the row names the answers; the card shows each
    // question with only its chosen answers, the rest on request.
    #[gpui_kit::test]
    fn answered_questions_show_what_was_chosen(cx: &mut gpui_kit::TestAppContext) {
        let output = json!({ "answers": [
            { "question": "Ship to staging first?", "answers": ["Staging"] },
            { "question": "Who should hear about it?", "answers": ["Email", "Chat"] }
        ]})
        .to_string();
        let view = with_call("question", "other", "completed", asked(), &output);
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("question-card").is_some());
        assert!(vcx.debug_bounds("tool-args").is_none(), "no generic card");
        assert!(vcx.debug_bounds("question-1").is_some());
        assert!(
            vcx.debug_bounds("question-option").is_none(),
            "only the answers"
        );
        let all = vcx.debug_bounds("question-all").expect("Show all options");
        vcx.simulate_click(all.center(), gpui_kit::Modifiers::none());
        assert!(
            vcx.debug_bounds("question-option").is_some(),
            "the others, dimmed"
        );
    }

    // A declined question is the user's choice: no warning, a quiet mark,
    // and the questions without answers.
    #[gpui_kit::test]
    fn declined_questions_are_not_an_error(cx: &mut gpui_kit::TestAppContext) {
        let view = with_call(
            "question",
            "other",
            "failed",
            asked(),
            "Error: Provider error: User declined question",
        );
        let (handle, pane) = open(cx, view);
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(vcx.debug_bounds("tool-meta-t1").is_some(), "says declined");
            assert!(
                vcx.debug_bounds("tool-preview-t1").is_none(),
                "no error line"
            );
        }
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("question-card").is_some());
        assert!(vcx.debug_bounds("question-answer").is_none());
        assert!(
            vcx.debug_bounds("question-option").is_some(),
            "the options asked"
        );
    }

    // A delegation shows what it expects back under its objective, before
    // "Show details"; the rest of the brief stays behind it.
    #[gpui_kit::test]
    fn a_delegation_shows_its_expected_output(cx: &mut gpui_kit::TestAppContext) {
        let view = with_call(
            "delegate",
            "other",
            "completed",
            json!({ "target_agent_id": "coder", "objective": "Add a cache",
                "context": "The index is slow.", "expected_output": "A summary of the change." }),
            "Delegation to agent 'coder' has been queued.",
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let expected = vcx
            .debug_bounds("delegate-expected")
            .expect("the expected output");
        let toggle = vcx.debug_bounds("delegate-toggle").expect("the details");
        assert!(expected.origin.y < toggle.origin.y, "before Show details");
    }

    // An acceptance that integrated nothing says why under its row.
    #[gpui_kit::test]
    fn a_refused_acceptance_says_why(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = open(
            cx,
            acceptance(
                "completed",
                "ACTION NEEDED: Conflict: the result overlaps edits already on the current \
                 branch in: src/index.rs. Nothing was changed. Resolve by delegating a new task.",
            ),
        );
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tool-preview-t1").is_some(), "the reason");
    }
}
