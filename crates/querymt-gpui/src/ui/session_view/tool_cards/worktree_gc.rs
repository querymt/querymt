//! The report card of a `/worktree gc` reply (`add-worktree-gc-card`,
//! design D4 to D6): a headline, one collapsible section per outcome, and
//! the note of the reply.
//!
//! A child module of `tool_cards`, so it uses that file's private helpers.
//! The reply was grouped once when it was decoded (`GcReply`); nothing is
//! counted or sorted here.

use super::*;
use crate::session::worktree_reply::{GcEntry, GcKind, GcReply, GcSection};

/// A report of at most this many entries starts with every section open.
pub(super) const OPEN_UP_TO: usize = 8;
/// The worktrees an open section lists before "N more worktrees".
pub(super) const SECTION_ROWS: usize = 20;

/// A section's rows start where its heading's content does after the chevron:
/// the chevron, which keeps its pixel size when the text is zoomed, plus the
/// button's padding and the gap, which scale (in rems).
const CHEVRON_PX: f32 = 12.;
const HEADING_SPACE: f32 = 0.625;

/// Key in `expanded` that inverts the default of a section.
fn section_key(key: &str, section: &GcSection) -> String {
    format!("{key}:gc-{}", section.slug())
}

/// Whether a section starts open: the report is small (design D4).
pub(super) fn open_by_default(total: usize) -> bool {
    total <= OPEN_UP_TO
}

/// Whether a section is open, given its default and whether its key is in
/// `expanded`. The one place that reads the inverted keys.
pub(super) fn section_open(total: usize, inverted: bool) -> bool {
    open_by_default(total) != inverted
}

pub(super) fn gc_card(key: &str, gc: &GcReply, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let headline = h_flex()
        .w_full()
        .items_center()
        .gap_2()
        .child(
            div()
                .debug_selector(|| {
                    if gc.total == 0 {
                        "gc-empty".into()
                    } else {
                        "gc-headline".into()
                    }
                })
                .min_w_0()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text)
                .child(selectable::text(gc.headline())),
        )
        .when(gc.dry_run, |el| {
            el.child(
                kit::chip("dry run", p)
                    .debug_selector(|| "gc-dry-run".into())
                    .text_color(p.muted),
            )
        });
    v_flex()
        .debug_selector(|| "gc-card".into())
        .w_full()
        .gap_2()
        .child(headline)
        .children(gc.sections.iter().map(|s| section(key, gc, s, rc)))
        .children(
            gc.note
                .as_ref()
                .map(|n| neutral_note(format!("{key}:gc-note"), n.clone(), rc)),
        )
        .into_any_element()
}

fn section(key: &str, gc: &GcReply, section: &GcSection, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let skey = section_key(key, section);
    let open = section_open(gc.total, rc.expanded.contains(&skey));
    let slug = section.slug();
    let attention = section.attention();
    let weak = rc.weak.clone();
    let toggle = skey.clone();
    let heading = kit::button(kit::keyed("gc-section", skey.clone()))
        .ghost()
        .xsmall()
        .min_w_0()
        // The heading is drawn from children, which give the button no name.
        .accessibility_label(format!("{}, {}", section.title(), section.entries.len()))
        .aria_expanded(open)
        .child(
            h_flex()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .child(kit::icon(
                    if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    },
                    CHEVRON_PX,
                    p.dim,
                ))
                .when(attention, |el| {
                    el.child(
                        div()
                            .debug_selector(|| "gc-warning".into())
                            .child(kit::icon(IconName::TriangleAlert, 12., p.warn)),
                    )
                })
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(if attention { p.warn } else { p.text })
                        .child(section.title()),
                )
                .child(
                    div()
                        .text_color(p.dim)
                        .child(section.entries.len().to_string()),
                ),
        )
        .on_click(move |_, _, cx| toggle_expanded(&weak, toggle.clone(), cx));
    let shown = section.entries.len().min(line_cap(&skey, SECTION_ROWS, rc));
    v_flex()
        .w_full()
        .gap_1()
        .child(
            h_flex().min_w_0().child(
                div()
                    .debug_selector(|| format!("gc-heading-{slug}"))
                    .min_w_0()
                    .child(heading),
            ),
        )
        .when(open, |el| {
            el.child(
                v_flex()
                    .ml(kit::rpx(CHEVRON_PX))
                    .pl(gpui_kit::rems(HEADING_SPACE))
                    .gap_1p5()
                    .children(
                        section.entries[..shown]
                            .iter()
                            .map(|e| row(gc, section, e, rc)),
                    )
                    .children(more_files(
                        &skey,
                        section.entries.len(),
                        SECTION_ROWS,
                        "worktree",
                        rc,
                    )),
            )
        })
        .into_any_element()
}

fn row(gc: &GcReply, section: &GcSection, e: &GcEntry, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let id = e.workspace_id.clone();
    let kept = matches!(section.kind, GcKind::Kept(_));
    // Also when none were kept: the agent leaves an empty list out.
    let refs_kept = matches!(section.kind, GcKind::Removed | GcKind::Reconciled);
    let facts = [
        Some(e.lifecycle_before.clone()).filter(|l| !l.is_empty()),
        refs_kept.then(|| {
            let n = e.retained_refs.len();
            format!("{n} {} kept", if n == 1 { "ref" } else { "refs" })
        }),
        e.archived_text(gc.dry_run).map(str::to_owned),
    ];
    v_flex()
        .debug_selector(|| format!("gc-row-{id}"))
        .w_full()
        .min_w_0()
        .gap_0p5()
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .items_baseline()
                .gap_x_3()
                .text_xs()
                // The id keeps its width until the row is too narrow for it
                // and the facts together: then the facts wrap below it.
                .child(mono_text(e.workspace_id.clone(), rc).truncate())
                .child(
                    h_flex()
                        .flex_none()
                        .ml_auto()
                        .gap_2()
                        .text_color(p.dim)
                        .children(facts.into_iter().flatten().map(|f| div().child(f))),
                ),
        )
        .when_some(e.detail_text().filter(|_| kept), |el, d| {
            el.child(
                div()
                    .min_w_0()
                    .text_xs()
                    .text_color(p.dim)
                    .child(selectable::text(d)),
            )
        })
        // Ref names wrap: cut off, their ends (the commit) could not be read.
        .children(
            e.pruned_refs
                .iter()
                .map(|r| mono_text(r.clone(), rc).text_color(p.dim)),
        )
        .into_any_element()
}
