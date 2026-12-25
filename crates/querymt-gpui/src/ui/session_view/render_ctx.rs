use super::*;
use crate::clock::Clock;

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
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "only tests build the compact density")
    )]
    Compact,
}

impl Density {
    pub(crate) fn is_compact(self) -> bool {
        self == Self::Compact
    }

    /// Lines of tool output and parameters shown before "N more lines".
    pub(super) fn output_lines(self) -> usize {
        match self {
            Self::Comfortable => OUTPUT_LINES,
            Self::Compact => 20,
        }
    }

    /// Lines of a generic card's arguments shown before "N more lines".
    pub(super) fn args_lines(self) -> usize {
        match self {
            Self::Comfortable => 12,
            Self::Compact => 6,
        }
    }

    /// Code lines of a read result shown before "N more lines".
    pub(super) fn read_lines(self) -> usize {
        match self {
            Self::Comfortable => READ_LINES,
            Self::Compact => 40,
        }
    }

    /// Height of the scrolling block of read results.
    pub(super) fn read_block_h(self) -> f32 {
        match self {
            Self::Comfortable => READ_BLOCK_MAX_H,
            Self::Compact => TOOL_LINE_H * 10.,
        }
    }

    /// Height of the scrolling block of terminal output.
    pub(super) fn terminal_block_h(self) -> f32 {
        match self {
            Self::Comfortable => TERMINAL_BLOCK_MAX_H,
            Self::Compact => TOOL_LINE_H * 10.,
        }
    }

    /// Height of the scrolling block of a diff.
    pub(super) fn diff_block_h(self) -> f32 {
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
    pub(super) fn row_pad(self) -> f32 {
        match self {
            Self::Comfortable => 24.,
            Self::Compact => 12.,
        }
    }

    /// A running work group with more than `.0` blocks shows only its last
    /// `.1` blocks behind a "+N previous" toggle.
    pub(super) fn live_tail(self) -> (usize, usize) {
        match self {
            Self::Comfortable => (3, 2),
            Self::Compact => (2, 1),
        }
    }

    /// Copy, undo, redo and fork show while the pointer is over the turn.
    pub(super) fn hover_actions(self) -> bool {
        self.is_compact()
    }

    /// The context ring, the details panel and the options panel exist.
    pub(super) fn has_panels(self) -> bool {
        !self.is_compact()
    }

    /// Lines the composer grows between.
    pub(crate) fn composer_lines(self) -> (usize, usize) {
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
    pub(super) fn composer_radius(self) -> f32 {
        match self {
            Self::Comfortable => 18.,
            Self::Compact => Self::HUD_SURFACE_RADIUS,
        }
    }

    /// Corner radius of the user's message bubble.
    pub(super) fn bubble_radius(self) -> f32 {
        match self {
            Self::Comfortable => 14.,
            Self::Compact => Self::HUD_SURFACE_RADIUS,
        }
    }

    /// Corner radius of a tool call's row, and of a chip.
    pub(super) fn chip_radius(self) -> f32 {
        match self {
            Self::Comfortable => 8.,
            Self::Compact => Self::HUD_CONTROL_RADIUS,
        }
    }
}

/// What tool content the agent returns on request.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub(super) struct ToolFetch {
    /// Complete tool content a load shortened (`querymt/session/toolContent`).
    pub(super) content: bool,
    /// The original of a tool's image (`querymt/session/toolImage`).
    pub(super) image: bool,
}

/// The workspace undo and redo a frame offers.
#[derive(Default)]
pub(super) struct Undo {
    /// They can be offered now (supported, idle, nothing pending).
    pub(super) ready: bool,
    /// User turns a workspace undo can go back to.
    pub(super) targets: HashSet<String>,
    /// User turn that redo restores (top of the undo stack).
    pub(super) redo: Option<String>,
}

/// Per-render facts the item renderer needs besides the item itself.
pub(super) struct RenderCtx {
    pub(super) p: Palette,
    /// Syntax colors of the active component theme (dark/light).
    pub(super) syntax: std::sync::Arc<gpui_kit::component::highlighter::HighlightTheme>,
    pub(super) weak: WeakEntity<SessionPane>,
    pub(super) density: Density,
    pub(super) smooth_scroll: smooth_scroll::SmoothScroll,
    pub(super) expanded: HashSet<String>,
    pub(super) running: bool,
    /// Index of the first item of the current (possibly running) turn.
    pub(super) last_turn_start: usize,
    /// Index of the transcript's last item: only it can still be streaming.
    pub(super) last_ix: usize,
    /// Items that close a turn → that turn's changes and end.
    pub(super) turn_end: HashMap<usize, TurnEnd>,
    /// Today and the time zone: the words for every time of the frame.
    pub(super) clock: Clock,
    pub(super) copied: Option<String>,
    pub(super) block_scrolls: Rc<RefCell<HashMap<String, ScrollHandle>>>,
    /// Viewers of the expanded edit cards, by tool call id.
    pub(super) diff_cards: HashMap<String, diff_view::DiffView>,
    /// Height of each expanded edit card's viewer, by tool call id: fitted
    /// to its diff, at most the density's diff block. Part of the row
    /// signature, so a card that changes height is measured again.
    pub(super) diff_card_h: HashMap<String, Pixels>,
    /// Workspace of the session: paths inside it are shown relative.
    pub(super) cwd: String,
    /// Items that close a turn → message id of that turn's user prompt.
    pub(super) turn_user: HashMap<usize, String>,
    /// What undo and redo can do now.
    pub(super) undo: Undo,
    /// Turn-closing items whose turn can be forked now (supported, idle,
    /// not rolled back, with an agent-identified fork point).
    pub(super) fork_points: HashSet<usize>,
    /// Turn-closing item of the turn whose diff panel is open.
    pub(super) diff_open: Option<usize>,
    /// Items from this index on were rolled back by an undo (shown dimmed).
    pub(super) reverted_from: Option<usize>,
    /// Agent of the open session; delegated child sessions live on it too.
    pub(super) agent_id: String,
    /// The session's delegations by id ([`crate::session::SessionView::delegations`]):
    /// an acceptance's row names the delegation it merges.
    pub(super) delegations: std::sync::Arc<HashMap<String, DelegationRef>>,
    /// Appearance setting: fade streamed reply and reasoning text in.
    pub(super) stream_fade: bool,
    pub(super) md: md::Kept,
    pub(super) references: Option<md::ReferenceLinks>,
    /// The session takes prompts: its messages can be quoted.
    pub(super) quotable: bool,
    /// What tool content the agent returns on request.
    pub(super) tool_fetch: ToolFetch,
    /// Developer mode: message metadata, `exit 0` of shell calls.
    pub(super) developer: bool,
    /// The window's rem size: text sizes and the line heights paired with
    /// them scale with it, so a change re-measures every row.
    pub(super) rem: Pixels,
    /// Theme interface family ([`kit::sans_family`]), resolved once per frame:
    /// prose wraps differently per family, so a change re-measures every row.
    pub(super) sans: SharedString,
    /// Theme monospace family ([`kit::mono_family`]), resolved once per frame.
    pub(super) mono: SharedString,
    /// The code size over the design's 13 px ([`kit::mono_scale`]): every
    /// monospace text size and its line height scale with it (absolute, not
    /// with the rem), so a change re-measures every row. Size monospace text
    /// with [`Self::mono_px`].
    pub(super) mono_scale: f32,
    /// The theme's corner radius ([`kit::radius`]), resolved once per frame.
    pub(super) radius: Pixels,
}

impl RenderCtx {
    /// [`kit::mono_px`] at this frame's code size.
    pub(super) fn mono_px(&self, design: f32) -> Pixels {
        kit::mono_px_at(self.mono_scale, design)
    }

    /// Tallest an edit card's diff grows before it scrolls: so many code
    /// lines, following the code size like the lines in it.
    pub(super) fn diff_block_h(&self) -> Pixels {
        self.mono_px(self.density.diff_block_h())
    }

    /// Item `ix` belongs to the turn still running.
    pub(super) fn live_turn(&self, ix: usize) -> bool {
        self.running && ix >= self.last_turn_start
    }

    pub(super) fn block_scroll(&self, key: &str) -> ScrollHandle {
        self.block_scrolls
            .borrow_mut()
            .entry(key.to_string())
            .or_default()
            .clone()
    }

    fn sig(&self, ix: usize, item: &Item) -> u64 {
        let mut h = crate::util::FastHasher::default();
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
            // Its header can change with the entries before the reply.
            ItemKind::Agent { body, .. } => {
                body.hash(&mut h);
                self.expanded
                    .contains(&front_matter_key(&item.key))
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
    fn hash_entries(&self, entries: &[WorkEntry], h: &mut crate::util::FastHasher) {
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
    fn hash_turn(&self, ix: usize, item: &Item, h: &mut crate::util::FastHasher) {
        self.turn_end.get(&ix).map(|end| end.changes).hash(h);
        self.live_turn(ix).hash(h);
        if let Some(user) = self.turn_user.get(&ix) {
            self.undo.ready.hash(h);
            self.undo.targets.contains(user).hash(h);
            (self.undo.redo.as_ref() == Some(user)).hash(h);
        }
        self.fork_points.contains(&ix).hash(h);
        (self.diff_open == Some(ix)).hash(h);
        self.reverted_from.is_some_and(|r| ix >= r).hash(h);
        (self.copied.as_deref() == Some(item.key.as_str())).hash(h);
        self.hash_globals(h);
    }

    /// What every row depends on: theme and agent abilities.
    pub(super) fn hash_globals(&self, h: &mut crate::util::FastHasher) {
        self.density.hash(h);
        // A pane with a palette of its own (the quick panel) can change it
        // while the rows stay: the accent follows the user's setting.
        for c in [self.p.text, self.p.accent, self.p.bg, self.p.card] {
            [c.h, c.s, c.l, c.a].map(f32::to_bits).hash(h);
        }
        (std::sync::Arc::as_ptr(&self.syntax) as usize).hash(h);
        self.tool_fetch.hash(h);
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
    pub(super) fn row_sig(&self, item: &Item, row: &RowSpec) -> u64 {
        let ix = row.ix;
        let ItemKind::Work(entries) = &item.kind else {
            return self.sig(ix, item);
        };
        let mut h = crate::util::FastHasher::default();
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

#[cfg(test)]
mod tests;
