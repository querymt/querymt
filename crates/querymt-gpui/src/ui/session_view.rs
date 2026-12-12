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

mod body;
mod chrome;
mod composer;
mod items;
mod render_ctx;
#[cfg(test)]
mod test_support;
mod tool_cards;
mod tools;
mod transcript;
mod work;
#[cfg(any(test, not(target_family = "wasm")))]
pub(crate) use chrome::RunLabels;
use chrome::activity;
#[cfg(test)]
use chrome::detached_notice_text;
use composer::usage_ring;
#[cfg(test)]
use items::{agent_message, fenced};
use items::{
    copied_badge, copy_tooltip, expansion_key, front_matter_key, render_item, row_frame,
    toggle_expanded, turn_actions, turn_actions_of, turn_group,
};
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

/// Strength of the composer's outline in the mode's tone. A starting value,
/// tuned by hand over a bright and a dark window (design D20).
const MODE_OUTLINE_STRENGTH: f32 = 0.45;

impl SessionPane {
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

    // ---- header -------------------------------------------------------------

    // ---- composer -----------------------------------------------------------

    // ---- page ---------------------------------------------------------------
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
