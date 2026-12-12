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

use super::{
    code, diff_view, find, inbox, mcp_composer, mcp_servers, md, preview, selectable,
    session_titles, smooth_scroll, start,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::input::{Enter, IndentInline, OutdentInline, Textarea};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarAxis, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

mod render_ctx;
#[cfg(test)]
mod test_support;
mod tool_cards;
mod tools;
mod transcript;
mod work;
pub(crate) use render_ctx::Density;
use render_ctx::RenderCtx;
pub(super) use tools::workspace_relative;
#[cfg(test)]
use tools::{
    DelegateBrief, PillState, QUEUED_PILL_TIP, SkillContent, clipped, has_own_card,
    humanize_tool_name, is_read, is_shell, link_ranges, normalized_tool_name, tool_card_frame,
    tool_preview_raw,
};
use tools::{
    accepted_delegation, card_heading, clipped_with_more, code_block, compact, detail_well,
    diff_card_heights, dock_fill, flat_frame, flat_note, line_cap, more_key, more_lines,
    needs_attention, render_tool, scroll_area, tool_label, tool_preview,
};
pub use transcript::Transcript;
use transcript::{Part, RowSpec, render_row, sample_transcript};
use work::{WorkPlan, render_block, render_work, work_header};
#[cfg(test)]
use work::{reasoning_title, work_blocks};

use super::connectors::oauth_flow_box;
use super::kit;
use super::kit::ButtonExt as _;
use super::kit::badged_tone;
use super::kit::{accent_btn, flat_btn};
use super::session_pane::{Blocked, SessionPane, SessionPaneEvent};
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
use start::{mode_tone, toolbar_button};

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

// ---------------------------------------------------------------------------
// Tool presentation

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
    let image = preview::user_attachment_image(a);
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
                Some(reply) => selectable::block(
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
                                    mcp_servers::request_selection(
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
            start::model_usage_dot(store, agent.as_deref(), model.as_ref(), direct_payer, p);
        let tip = model
            .clone()
            .map(|m| start::model_tooltip(self.store.clone(), agent.clone(), m, direct_payer));
        if let Some(v) = view
            && let Some(m) = model.as_ref().filter(|m| m.node_id.is_some())
            && direct_payer
        {
            let (store, agent, model) = (self.store.clone(), v.agent_id.clone(), m.clone());
            cx.defer(move |cx| store.update(cx, |s, cx| s.load_remote_usage(&agent, &[model], cx)));
        }
        let button =
            start::model_toolbar_button("s-model", label, model.as_ref(), pending, usage, p)
                .when_some(tip, |el, tip| el.tooltip(tip))
                .when(has_models && !pending, |el| {
                    el.on_click(cx.listener(|_, _, _, cx| cx.emit(SessionPaneEvent::ModelPicker)))
                });
        match reasoning {
            Some((text, level)) => {
                badged_tone(button, &text, start::reasoning_color(&level, p), p).into_any_element()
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
                    session_titles::TitleMenuRow::new(&self.store, key, local, cx)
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

        let plus = start::add_menu(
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

        let mcp_chips = mcp_composer::chip_row(self, p, cx).map(|s| s.pt_1p5());
        let attachments = preview::attachment_strip(self, p, cx).map(|s| s.pt_1p5());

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
                    .on_paste(start::paste_handler(cx)),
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
            &inbox::RequestFilter::Session(SessionKey::new(&agent_id, &session_id)),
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
            start::drop_zone("session-drop", composer, &p, cx).shadow(halo)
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
            kept: crate::ui::md::Kept,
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
        let kept = crate::ui::md::Kept::default();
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

#[cfg(test)]
mod find_tests {
    use gpui_kit::AppContext as _;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;

    use crate::session::SessionView;
    use crate::ui::find;
    use crate::ui::session_pane::{SessionPane, open_pane_for_test};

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

    use crate::session::SessionView;
    use crate::ui::find;
    use crate::ui::session_pane::{SessionPane, open_pane_for_test};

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
mod detached_tests {
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
    use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};
    use serde_json::{Value, json};

    use super::detached_notice_text;
    use crate::rpc::RpcClient;
    use crate::session::SessionView;
    use crate::ui::session_pane::{SessionPane, open_pane_for_test};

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
