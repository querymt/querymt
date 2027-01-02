use super::*;

/// Virtualized transcript: a gpui `ListState` plus per-item snapshots, re-measured
/// only where an item's signature (revision, expansion, turn state) changed.
pub struct Transcript {
    pub list: ListState,
    pub(super) items: Rc<RefCell<Vec<Rc<Row>>>>,
    pub(super) sigs: Vec<u64>,
    /// Item keys, to recognise older history prepended above the current first item.
    keys: Vec<String>,
    /// The pending requests, a row each after the items' rows, and the focus
    /// of that row: the list keeps drawing a row with the keyboard in it, so
    /// typing goes on while it is scrolled away.
    pub(super) requests: Vec<(String, FocusHandle)>,
    btw_stamp: Option<(String, usize, bool)>,
    session: Option<SessionKey>,
    places: HashMap<SessionKey, ScrollAnchor>,
    pending_place: Option<ScrollAnchor>,
    warm: Vec<(SessionKey, WarmViewport)>,
    presented: Option<(Size<Pixels>, Pixels)>,
    preview_key: Option<SessionKey>,
    restore_cancelled: bool,
    restore_wheel: Pixels,
    pub(super) scroll_hooked: bool,
    /// Scroll positions of the fixed-height tool blocks, by block key. They
    /// outlive re-renders (the list re-creates items) so the scrollbars can
    /// read the real overflow.
    pub(super) block_scrolls: Rc<RefCell<HashMap<String, ScrollHandle>>>,
    /// Measured height of the floating composer area, so the list can pad
    /// its end and the last message can scroll clear of the composer.
    pub(super) composer_h: Rc<Cell<f32>>,
    /// The rem the rows were measured with.
    rem: Pixels,
    /// Previous frame's telemetry sample (only used while export is on).
    pub(super) probe: Rc<RefCell<ScrollProbe>>,
    /// Parsed Markdown of the rows, kept while they are off screen.
    pub(crate) md: md::Kept,
}

/// The first visible transcript row, including how far it was clipped.
/// Tail-following needs no anchor: a freshly opened transcript follows by default.
struct ScrollAnchor {
    row: String,
    offset: Pixels,
}

/// Last transcript frame seen by the telemetry sampler.
#[derive(Default)]
pub(super) struct ScrollProbe {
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
pub(super) const SLOW_FRAME_MS: f64 = 33.;

impl ScrollProbe {
    /// Row `row` was built, starting at `started` (ms).
    pub(super) fn row_built(&mut self, row: &Row, started: f64) {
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
pub(super) const JUMP_SLACK_PX: f32 = 40.;

/// After the transcript list's layout: record where the content is, and flag
/// frames whose visible movement disagrees with the injected scroll input.
pub(super) fn sample_transcript(
    list: &ListState,
    probe: &RefCell<ScrollProbe>,
    smooth: &smooth_scroll::SmoothScroll,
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
            requests: vec![],
            btw_stamp: None,
            session: None,
            places: HashMap::new(),
            pending_place: None,
            warm: Vec::new(),
            presented: None,
            preview_key: None,
            restore_cancelled: false,
            restore_wheel: Pixels::ZERO,
            scroll_hooked: false,
            block_scrolls: Rc::default(),
            composer_h: Rc::new(Cell::new(0.)),
            rem: px(0.),
            probe: Rc::default(),
            md,
        }
    }

    /// Save the rendered session's position, not the pane's possibly unrendered target.
    pub(in crate::ui) fn leave_session(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        let anchor = self.pending_place.take().or_else(|| {
            if self.list.is_following_tail() || self.list.is_scrolled_to_end() == Some(true) {
                return None;
            }
            let top = self.list.logical_scroll_top();
            let items = self.items.borrow();
            let row = items.get(top.item_ix)?;
            if matches!(row.item.kind, ItemKind::Notice { .. }) {
                // Client notices may not exist after a reload. Anchor a measured
                // message still on screen, at its current position instead.
                let viewport = self.list.viewport_bounds();
                let (message, bounds) = items
                    .iter()
                    .enumerate()
                    .skip(top.item_ix + 1)
                    .map_while(|(ix, row)| Some((row, self.list.bounds_for_item(ix)?)))
                    .take_while(|(_, bounds)| bounds.top() < viewport.bottom())
                    .find(|(row, _)| {
                        matches!(
                            row.item.kind,
                            ItemKind::User { local: false, .. } | ItemKind::Agent { .. }
                        )
                    })?;
                return Some(ScrollAnchor {
                    row: message.key.clone(),
                    offset: viewport.top() - bounds.top(),
                });
            }
            Some(ScrollAnchor {
                row: row.key.clone(),
                offset: top.offset_in_item,
            })
        });
        if let Some(anchor) = anchor {
            self.places.insert(session, anchor);
        }
    }

    pub(in crate::ui) fn cancel_restore(&mut self) {
        self.preview_key = None;
        self.restore_cancelled = true;
        self.pending_place = None;
        self.restore_wheel = Pixels::ZERO;
    }

    pub(in crate::ui) fn discard_restore_wheel(&mut self) {
        self.restore_wheel = Pixels::ZERO;
    }

    pub(super) fn has_restore_wheel(&self) -> bool {
        self.restore_wheel != Pixels::ZERO
    }

    pub(super) fn queue_restore_wheel(&mut self, distance: Pixels) -> bool {
        if !self.restoring_place() && !self.has_restore_wheel() {
            return false;
        }
        self.restore_wheel += distance;
        true
    }

    pub(super) fn replay_restore_wheel(&mut self, cx: &App) -> bool {
        let top = self.list.logical_scroll_top();
        if self
            .keys
            .get(top.item_ix)
            .is_some_and(|key| !self.md.row_ready(key, cx))
        {
            return false;
        }
        let distance = std::mem::take(&mut self.restore_wheel);
        if distance == Pixels::ZERO {
            return false;
        }
        self.list.scroll_by(distance);
        true
    }

    pub(super) fn restoring_place(&self) -> bool {
        self.pending_place.is_some()
    }

    fn restore_place(&mut self, more_expected: bool) {
        let Some(place) = &self.pending_place else {
            return;
        };
        if let Some(item_ix) = self.keys.iter().position(|key| *key == place.row) {
            // scroll_to pauses follow, but lets scrolling back to the end re-engage it.
            self.list.scroll_to(ListOffset {
                item_ix,
                offset_in_item: place.offset,
            });
        } else if more_expected {
            return;
        } else {
            // No anchor to scroll relative to: don't replay against the tail.
            self.discard_restore_wheel();
        }
        self.pending_place = None;
    }

    pub(super) fn sync(
        &mut self,
        session: &SessionKey,
        view: &[Item],
        more_expected: bool,
        rc: &RenderCtx,
    ) {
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
        if self.session.as_ref() != Some(session) {
            self.leave_session();
            self.session = Some(session.clone());
            self.presented = None;
            self.preview_key = Some(session.clone());
            self.restore_cancelled = false;
            self.discard_restore_wheel();
            self.pending_place = self.places.remove(session);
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
            self.requests.clear();
            self.btw_stamp = None;
            self.rem = rc.rem;
            self.sigs = sigs;
            self.keys = keys;
            self.list.set_follow_mode(FollowMode::Tail);
            self.restore_place(more_expected);
            return;
        }
        // Rows kept at both ends (same key) update in place; the rows between
        // them are replaced with one splice. Older history prepended above,
        // or a large work group opening into one row per block, is a single
        // splice, so the list's scroll anchor shifts with it.
        // Another interface size changes every row: the reader stays at the
        // same part of the row at the top.
        let resized = std::mem::replace(&mut self.rem, rc.rem) != rc.rem;
        if resized {
            self.list.remeasure();
        }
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
                if resized {
                    continue;
                }
                // Height changed, not identity: keep the reader's offset
                // inside a potentially tall row.
                self.list.remeasure_items(old_ix..old_ix + 1);
                crate::telemetry::record_remeasure();
            } else if items[old_ix].ix != specs[new_ix].ix {
                // Keep the measured row, but update the index captured by its actions.
                Rc::make_mut(&mut items[old_ix]).ix = specs[new_ix].ix;
            }
        }
        let (old_mid, new_mid) = (head..old_len - tail, head..new_len - tail);
        if !old_mid.is_empty() || !new_mid.is_empty() {
            // A prepend and append in one update can replace the whole list,
            // including the visible row. Preserve its offset across that splice.
            let top = self.list.logical_scroll_top();
            let kept_top = (!self.list.is_following_tail() && old_mid.contains(&top.item_ix))
                .then(|| keys.iter().position(|key| *key == self.keys[top.item_ix]))
                .flatten();
            let fresh: Vec<Rc<Row>> = specs[new_mid.clone()].iter().map(&mut row).collect();
            items.splice(old_mid.clone(), fresh);
            self.list.splice(old_mid, new_mid.len());
            if let Some(item_ix) = kept_top {
                self.list.scroll_to(ListOffset { item_ix, ..top });
            }
            if head == 0 && tail == old_len && old_len > 0 {
                tracing::debug!(rows = new_mid.len(), "older history rows prepended");
            }
        }
        drop(items);
        self.sigs = sigs;
        self.keys = keys;
        self.restore_place(more_expected);
    }

    /// End the list with a row for each of the pending `requests`, after
    /// [`Self::sync`]. New ones come last, so the rows that stay are not
    /// touched and the reader's place in them is kept.
    pub(super) fn sync_requests(&mut self, requests: &[String], cx: &mut App) {
        let first = self.first_request();
        for i in (0..self.requests.len()).rev() {
            if !requests.contains(&self.requests[i].0) {
                self.requests.remove(i);
                self.list.splice(first + i..first + i + 1, 0);
            }
        }
        for key in requests {
            if !self.requests.iter().any(|(k, _)| k == key) {
                let (end, focus) = (first + self.requests.len(), cx.focus_handle());
                self.list.splice_focusable(end..end, [Some(focus.clone())]);
                self.requests.push((key.clone(), focus));
            }
        }
    }

    /// Synchronize the auxiliary answer row after the conversation and input rows.
    pub(super) fn sync_btw(&mut self, answer: Option<&crate::store::btw::Exchange>) {
        let stamp = answer.map(|e| (e.id.clone(), e.text.len(), e.terminal.is_some()));
        let at = self.first_request() + self.requests.len();
        match (self.btw_stamp.as_ref(), stamp.as_ref()) {
            (None, Some(_)) => self.list.splice(at..at, 1),
            (Some(_), None) => self.list.splice(at..at + 1, 0),
            (Some(old), Some(new)) if old != new => self.list.remeasure_items(at..at + 1),
            _ => {}
        }
        self.btw_stamp = stamp;
    }

    /// The list row of the first pending request.
    pub(super) fn first_request(&self) -> usize {
        self.keys.len()
    }

    /// Index, in the view's items, of the item at the top of the viewport.
    pub(crate) fn top_item(&self) -> usize {
        let row = self.list.logical_scroll_top().item_ix;
        let items = self.items.borrow();
        items.get(row).or(items.last()).map_or(0, |r| r.ix)
    }

    /// The first list row of the item `key`.
    pub(crate) fn row_of_item(&self, key: &str) -> Option<usize> {
        self.items.borrow().iter().position(|r| r.item.key == key)
    }

    /// Tail-following stops when the user scrolls up and re-engages at the
    /// bottom; `is_scrolled_to_end` is `None` while items are unmeasured.
    pub(super) fn at_bottom(&self) -> bool {
        self.list.is_following_tail()
    }
}

/// One transcript list row: a whole view item, or part of a large work
/// group (see [`SPLIT_BLOCKS`]).
#[derive(Clone)]
pub(super) struct Row {
    item: Rc<Item>,
    /// Index of the item in the view.
    ix: usize,
    part: Part,
    pub(super) key: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Part {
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
pub(super) struct RowSpec {
    pub(super) ix: usize,
    pub(super) part: Part,
    key: String,
}

/// Rows of the view: one per item, and a large expanded work group as its
/// header plus one row per visible block.
pub(super) fn transcript_rows(view: &[Item], rc: &RenderCtx) -> Vec<RowSpec> {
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

pub(super) fn render_row(row: &Row, rc: &RenderCtx) -> AnyElement {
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

mod warm;
use warm::WarmViewport;

#[cfg(test)]
mod tests;
