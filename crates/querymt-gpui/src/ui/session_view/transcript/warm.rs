use super::*;

// A pane keeps at most half a MiB of detached previews, not live session state.
const BUDGET: usize = 512 * 1024;
const ENTRIES: usize = 4;
const ROWS: usize = 32;
const MARGIN: f32 = 96.;

pub(super) struct WarmViewport {
    rows: Box<[WarmRow]>,
    generation: u64,
    window_size: Size<Pixels>,
    rem: Pixels,
}

struct WarmRow {
    text: Box<str>,
    user: bool,
    y: Pixels,
}

fn entry_overhead(key: &SessionKey) -> usize {
    size_of::<(SessionKey, WarmViewport)>() + key.agent.as_str().len() + key.session.as_str().len()
}

impl WarmViewport {
    fn bytes(&self, key: &SessionKey) -> usize {
        entry_overhead(key)
            + self
                .rows
                .iter()
                .map(|row| size_of::<WarmRow>() + row.text.len())
                .sum::<usize>()
    }
}

impl Transcript {
    pub(in crate::ui) fn remember_viewport(&mut self, open: &crate::session::open::OpenSession) {
        let key = &open.key;
        let view = &open.view;
        if self.session.as_ref() != Some(key) || self.presented.is_none() {
            // A rapid switch through an unpainted or still-loading session
            // must not replace its last usable preview.
            return;
        }
        self.warm.retain(|(k, _)| k != key);
        if !open.link().connected
            || view.loading
            || view.running()
            || view.undo_pending
            || view.error.is_some()
            || view.history_error.is_some()
            || self.list.is_following_tail()
            || self.list.is_scrolled_to_end() == Some(true)
            || view.reverted_from().is_some()
            || view.access.is_some()
            || !self.requests.is_empty()
        {
            return;
        }
        let Some((window_size, rem)) = self.presented else {
            return;
        };
        let viewport = self.list.viewport_bounds();
        let top = self.list.logical_scroll_top();
        let pixel_scale = f32::from(rem) / kit::REM_BASE_PX;
        let pad = px(TRANSCRIPT_TOP_FADE_H * pixel_scale);
        let margin = px(MARGIN * pixel_scale);
        let items = self.items.borrow();
        let mut rows = Vec::new();
        let mut bytes = entry_overhead(key);
        if bytes >= BUDGET {
            return;
        }
        for (ix, row) in items.iter().enumerate().skip(top.item_ix).take(ROWS + 1) {
            let Some(bounds) = self.list.bounds_for_item(ix) else {
                break;
            };
            let y = bounds.top() - viewport.top() + pad;
            if y >= viewport.size.height + margin {
                break;
            }
            // Rich widgets, tool output, attachments and transient notices are
            // not copied. If one is on screen use the cold path instead.
            let content = match &row.item.kind {
                ItemKind::Agent { body: 0, text } => Some((false, text.as_str())),
                ItemKind::User {
                    text,
                    local: false,
                    command: None,
                    attachments,
                } if attachments.is_empty() => Some((true, find::user_body(text))),
                _ => None,
            };
            let Some((user, text)) = content.filter(|(_, text)| passive_prose(text)) else {
                if y < viewport.size.height {
                    return;
                }
                break;
            };
            let cost = text.len() + size_of::<WarmRow>();
            if rows.len() == ROWS || cost > BUDGET - bytes {
                if y < viewport.size.height {
                    return;
                }
                break;
            }
            bytes += cost;
            rows.push(WarmRow {
                text: text.into(),
                user,
                y,
            });
        }
        if rows.is_empty() {
            return;
        }
        drop(items);
        self.keep_viewport(
            key.clone(),
            WarmViewport {
                rows: rows.into_boxed_slice(),
                generation: open.link().generation,
                window_size,
                rem,
            },
        );
    }

    fn keep_viewport(&mut self, key: SessionKey, viewport: WarmViewport) {
        let bytes = viewport.bytes(&key);
        if bytes > BUDGET {
            return;
        }
        self.warm.retain(|(k, _)| k != &key);
        while self.warm.len() >= ENTRIES
            || self
                .warm
                .iter()
                .map(|(key, view)| view.bytes(key))
                .sum::<usize>()
                + bytes
                > BUDGET
        {
            self.warm.remove(0);
        }
        self.warm.push((key, viewport));
    }

    pub(in crate::ui) fn forget_return(&mut self, key: &SessionKey) {
        self.warm.retain(|(k, _)| k != key);
        self.places.remove(key);
        if self.session.as_ref() == Some(key) {
            self.cancel_restore();
            self.presented = None;
        }
    }

    pub(in crate::ui) fn invalidate_preview(&mut self, key: &SessionKey) {
        self.warm.retain(|(k, _)| k != key);
        if self.session.as_ref() == Some(key) {
            self.preview_key = None;
            self.presented = None;
        }
    }

    pub(in crate::ui) fn note_live_viewport(&mut self, window: &Window) {
        self.preview_key = None;
        self.presented = Some((window.viewport_size(), window.rem_size()));
    }

    pub(in crate::ui) fn waiting_for_place(&self, loading: bool) -> bool {
        !self.restore_cancelled && (self.restoring_place() || loading)
    }

    pub(in crate::ui::session_view) fn warm_element(
        &mut self,
        key: &SessionKey,
        generation: u64,
        window: &Window,
        rc: &RenderCtx,
    ) -> Option<AnyElement> {
        if self.preview_key.as_ref() != Some(key) {
            return None;
        }
        let index = self.warm.iter().position(|(k, _)| k == key)?;
        let (_, cached) = &self.warm[index];
        if cached.generation != generation
            || cached.window_size != window.viewport_size()
            || cached.rem != window.rem_size()
        {
            self.warm.remove(index);
            self.preview_key = None;
            return None;
        }
        let rows = cached.rows.iter().enumerate().map(|(ix, row)| {
            let text =
                md::passive_markdown(SharedString::from(row.text.as_ref()), &rc.p, rc.mono_scale);
            let body = if row.user {
                v_flex().w_full().items_end().pt_2().child(
                    v_flex()
                        .max_w(relative(0.86))
                        .min_w_0()
                        .items_stretch()
                        .child(
                            super::super::items::prose(
                                div()
                                    .min_w_0()
                                    .px_3p5()
                                    .py(kit::rpx(if rc.density.is_compact() { 6. } else { 8. }))
                                    .rounded(kit::rpx(rc.density.bubble_radius()))
                                    .bg(rc.p.accent_dim),
                                rc.density,
                            )
                            .child(text),
                        ),
                )
            } else {
                super::super::items::prose(v_flex().w_full().px_1(), rc.density).child(text)
            };
            div()
                .id(ix)
                .absolute()
                .top(row.y)
                .left_0()
                .right_0()
                .child(row_frame(0, body.into_any_element(), (true, false), rc))
        });
        let preview = div()
            .id("warm-transcript")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .block_mouse_except_scroll()
            .children(rows);
        #[cfg(test)]
        let preview = gpui_kit::test::TestSupportExt::test_support(preview);
        Some(preview.into_any_element())
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn viewport_budget_evicts_the_oldest_entries() {
    let mut transcript = Transcript::new();
    let geometry = Size::default();
    let bytes = BUDGET / 3;
    for i in 0..5 {
        let rows = vec![WarmRow {
            text: "x".repeat(bytes - 1024).into_boxed_str(),
            user: false,
            y: Pixels::ZERO,
        }];
        transcript.keep_viewport(
            SessionKey::new("agent", i.to_string()),
            WarmViewport {
                rows: rows.into_boxed_slice(),
                generation: 1,
                window_size: geometry,
                rem: Pixels::ZERO,
            },
        );
    }
    let remaining: Vec<_> = transcript
        .warm
        .iter()
        .map(|(key, _)| key.session.as_str())
        .collect();
    assert_eq!(remaining, ["2", "3", "4"]);
    let charged: usize = transcript
        .warm
        .iter()
        .map(|(key, view)| view.bytes(key))
        .sum();
    assert_eq!(
        charged,
        3 * (bytes - 1024 + size_of::<WarmRow>() + entry_overhead(&SessionKey::new("agent", "0")))
    );
    assert!(charged + bytes > BUDGET);
    assert!(charged <= BUDGET);
}

// Prose and ordinary code render without actions. Other widgets (including
// diagrams, tables, and external media) use the authoritative cold path.
fn passive_prose(text: &str) -> bool {
    !text.contains('<')
        && !text.contains("![")
        && !text.lines().any(|line| {
            let line = line.trim();
            let info = line.trim_start_matches(['`', '~']);
            ((line.starts_with("```") || line.starts_with("~~~"))
                && info
                    .split_whitespace()
                    .next()
                    .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid")))
                || (line.contains('|')
                    && line.bytes().all(|b| matches!(b, b'|' | b':' | b'-' | b' ')))
        })
}
