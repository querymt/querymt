use super::*;

/// Longest reasoning title, in chars (desktop `previewMaxLength`).
pub(super) const REASONING_TITLE_MAX: usize = 122;

/// Source bytes parsed for a raw-reasoning title; the title only shows its start.
pub(super) const REASONING_TITLE_SOURCE: usize = 2048;

/// Plain-text title of a reasoning entry, without markdown syntax.
pub(super) fn reasoning_title(text: &str) -> String {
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
pub(super) fn work_blocks(entries: &[WorkEntry]) -> Vec<Range<usize>> {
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
pub(super) const SPLIT_BLOCKS: usize = 12;

/// How a work group shows: its blocks, the visible ones, and its header.
pub(super) struct WorkPlan {
    /// A settled turn's group: a summary row, open or closed.
    settled: bool,
    open: bool,
    /// Blocks a running group shows whole; more are folded to its tail.
    collapse_above: usize,
    blocks: Vec<Range<usize>>,
    /// Blocks shown: `blocks[visible_from..]` (none for a closed summary).
    visible_from: usize,
    /// The last visible block is the live end of a running turn.
    pub(super) live_tail: bool,
}

impl WorkPlan {
    pub(super) fn of(ix: usize, item: &Item, entries: &[WorkEntry], rc: &RenderCtx) -> Self {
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

    pub(super) fn visible(&self) -> &[Range<usize>] {
        &self.blocks[self.visible_from..]
    }

    fn hidden(&self) -> usize {
        if self.settled { 0 } else { self.visible_from }
    }

    /// A header row: the settled summary, or the running group's toggle.
    pub(super) fn has_header(&self) -> bool {
        self.settled || self.hidden() > 0 || self.open && self.blocks.len() > self.collapse_above
    }

    pub(super) fn split(&self) -> bool {
        self.visible().len() > SPLIT_BLOCKS
    }
}

/// A reasoning block (desktop `SessionReasoningBlock`). A run of provider
/// summaries is titled by the latest one and opens as a `-` list; a single
/// summary is a plain row. Raw reasoning opens as markdown.
pub(super) fn render_reasoning(thoughts: &[&Thought], live: bool, rc: &RenderCtx) -> AnyElement {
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
        .min_h(kit::rpx(29.))
        .rounded(kit::rpx(8.))
        .text_xs()
        .child(
            div()
                .w(kit::rpx(20.))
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
pub(super) fn render_work(
    ix: usize,
    item: &Item,
    entries: &[WorkEntry],
    rc: &RenderCtx,
) -> AnyElement {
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
pub(super) fn render_block(entries: &[WorkEntry], live: bool, rc: &RenderCtx) -> AnyElement {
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
pub(super) fn work_header(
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
                .rounded(kit::rpx(8.))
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
            .min_h(kit::rpx(29.))
            .rounded(kit::rpx(8.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .text_xs()
            .child(
                div()
                    .w(kit::rpx(20.))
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

#[cfg(test)]
mod tests;
