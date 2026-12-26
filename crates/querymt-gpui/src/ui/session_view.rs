//! Session page, modelled on the desktop app's chat view: header with status
//! and context ring, a virtualized transcript (user bubbles, markdown replies,
//! collapsible work groups of reasoning + tool calls with diffs / terminal
//! output), an activity bar, a scroll-to-latest pill, pending requests, the
//! plan, and a composer that mirrors the desktop one (+ / model / options,
//! stop, steer / queue, attachments).
//!
//! The page is split by what it draws: `render_ctx` (density and the render
//! context), `transcript` (the list), `items`, `tools` and `work` (the rows),
//! `chrome` (the title bar), `composer` and `body` (the page itself). Each has
//! its tests in a child `tests.rs`.

use std::cell::{Cell, RefCell};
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
use gpui_kit::component::button::{Button, ButtonVariants as _};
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
#[cfg(test)]
mod draft_tests;
mod drafts;
mod items;
mod quotes;
#[cfg(test)]
mod quotes_tests;
#[cfg(test)]
mod read_image_tests;
mod render_ctx;
#[cfg(test)]
mod split_send_tests;
#[cfg(test)]
mod test_support;
mod tool_cards;
mod tools;
mod transcript;
#[cfg(test)]
mod waiting_tests;
mod work;
#[cfg(any(test, not(target_family = "wasm")))]
pub(crate) use chrome::RunLabels;
use chrome::activity;
#[cfg(test)]
use chrome::detached_notice_text;
use composer::usage_ring;
#[cfg(test)]
use items::agent_message;
use items::{
    copied_badge, copy_tooltip, expansion_key, front_matter_key, header_block, header_toggle,
    render_item, row_frame, toggle_expanded, turn_actions, turn_actions_of, turn_group,
};
pub(crate) use quotes::QuoteComment;
pub(crate) use render_ctx::Density;
use render_ctx::{RenderCtx, ToolFetch};
pub(super) use tools::workspace_relative;
#[cfg(test)]
use tools::{
    DelegateBrief, PillState, QUEUED_PILL_TIP, SkillContent, clipped, has_own_card,
    normalized_tool_name, tool_card_frame, tool_preview_raw,
};
use tools::{
    accepted_delegation, card_heading, clipped_with_more, code_block, compact, detail_well,
    diff_card_heights, dock_fill, flat_frame, flat_note, line_cap, more_key, more_lines,
    needs_attention, render_tool, scroll_area, tool_label, tool_preview,
};
pub use transcript::Transcript;
use transcript::{Part, RowSpec, render_row, sample_transcript};
use work::{WorkPlan, render_block, render_work, work_header};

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
const COPIED_DETAILS_PEER: &str = "@details-peer";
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
        self.items.copied = Some(key.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1200))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.items.copied.as_deref() == Some(key.as_str()) {
                    this.items.copied = None;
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

    /// Ask to fork the turn closing at item `ix`, named by its turn and
    /// message ids so the request survives rows moving.
    pub(super) fn request_fork_at(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(event) = self.view(cx).and_then(|v| {
            Some(SessionPaneEvent::Fork {
                turn: v.turn_key(ix)?.to_owned(),
                message_id: v.fork_point(ix)?.to_owned(),
            })
        }) else {
            return;
        };
        cx.emit(event);
    }

    fn copy_turn(&mut self, ix: usize, key: String, cx: &mut Context<Self>) {
        let text = self.view(cx).map(|v| v.turn_text(ix)).unwrap_or_default();
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.flash_copied(key, cx);
    }

    /// Show the first pending request from its top.
    fn scroll_to_request(&mut self, cx: &mut Context<Self>) {
        self.transcript.list.scroll_to(ListOffset {
            item_ix: self.transcript.first_request(),
            offset_in_item: px(0.),
        });
        cx.notify();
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
        self.sync_draft(window, cx);
        self.render_session(window, cx)
    }
}
