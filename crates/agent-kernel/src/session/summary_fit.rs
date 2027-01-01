//! Fitting a summary request into the window of the model that writes it.
//!
//! A compaction sends the whole history to a model with a window of its own,
//! and asks for a reply of up to [`SUMMARY_OUTPUT_TOKENS`]. History that fills
//! the session's window therefore often does not fit the summary request: the
//! reply needs room, and our token estimate runs low. [`shrink`] shortens the
//! history just far enough, oldest and bulkiest first, and
//! [`SummaryFit::output_options`] sizes the reply to what is left.
//!
//! The levels, each tried only when the one before did not fit:
//!
//! 1. the history as it is;
//! 2. long tool outputs cut to their head and tail;
//! 3. every tool output replaced by the placeholder pruning uses;
//! 4. the oldest exchanges dropped, a whole exchange at a time so a tool call
//!    never loses its result. The newest exchange and a leading summary stay.
//!
//! The user's recent prompts are appended verbatim to the summary from the
//! full history, and a summary written from a shortened history says what its
//! writer did not see ([`ShrinkLevel::coverage_note`]), so the next request
//! (or a worktree successor seeded with it) knows to look in the stored
//! transcript.

use crate::session::context_budget::{self, summary_room, usable_window};
#[cfg(test)]
use querymt::chat::GenerationOptions;
use querymt::chat::{ChatRole, ToolResultPart};
use querymt_agent_core::model::{AgentMessage, MessagePart, PromptContentError};
use std::collections::HashSet;

/// The reply a summary is sized for. Summaries are asked to be concise, so
/// this is far more than they take.
pub(crate) const SUMMARY_OUTPUT_TOKENS: u32 = 16_000;

/// Characters kept, in all, of a cut tool output.
const TOOL_CLIP_CHARS: usize = 2_000;

/// What a summary request has to fit into.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SummaryFit {
    /// The window of the model that writes the summary.
    pub window: u64,
    /// Margin on the estimated size of the request, from the session's
    /// calibration.
    pub margin: f64,
    /// The most the model may write: the lower of the catalog's output limit
    /// and the `max_tokens` the model is configured with, when either is known.
    pub output_limit: Option<u32>,
    /// The provider takes a per-request `max_tokens`.
    pub honours_max_tokens: bool,
}

impl SummaryFit {
    /// The largest summary request that still leaves room for the reply the
    /// model can actually write.
    ///
    /// When the provider takes a per-request cap the reply is fitted down to
    /// what the prompt leaves ([`Self::reply_cap`]), so the reserve may be
    /// clipped to keep room for the history ([`summary_room`]). When it does
    /// not, the provider sets aside its whole configured cap, so all of it is
    /// reserved: [`Self::output_limit`] (which includes the configured
    /// `max_tokens`), or [`Self::output_cap`] when that is unknown. A cap
    /// that leaves no room in the window gives `0`: no history fits.
    pub(crate) fn prompt_target(&self) -> usize {
        let room = if self.honours_max_tokens {
            summary_room(self.window, self.output_cap())
        } else {
            let reserve = self.output_limit.unwrap_or_else(|| self.output_cap());
            usable_window(self.window).saturating_sub(u64::from(reserve))
        };
        usize::try_from(room).unwrap_or(usize::MAX)
    }

    /// The reply asked for: [`SUMMARY_OUTPUT_TOKENS`], or the model's own
    /// output limit when that is lower.
    pub(crate) fn output_cap(&self) -> u32 {
        self.output_limit.map_or(SUMMARY_OUTPUT_TOKENS, |limit| {
            limit.min(SUMMARY_OUTPUT_TOKENS)
        })
    }

    /// The reply cap for a request of `prompt_tokens`: [`Self::output_cap`]
    /// fitted to the room the prompt leaves, `0` when it leaves none. `None`
    /// when the provider takes no per-request cap, in which case its own
    /// configuration applies.
    pub(crate) fn reply_cap(&self, prompt_tokens: usize) -> Option<u32> {
        self.honours_max_tokens
            .then(|| context_budget::fit_output(self.window, self.output_cap(), prompt_tokens))
    }

    /// Generation options for a request of `prompt_tokens`, with the reply
    /// capped as [`Self::reply_cap`] says. Empty when the provider takes no
    /// per-request cap.
    #[cfg(test)]
    pub(crate) fn output_options(&self, prompt_tokens: usize) -> GenerationOptions {
        self.reply_cap(prompt_tokens)
            .map_or(GenerationOptions::NONE, |cap| {
                GenerationOptions::NONE.with_max_tokens(cap)
            })
    }
}

/// How far a history was shortened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShrinkLevel {
    /// It fit as it was.
    Whole,
    /// Long tool outputs were cut.
    ToolOutputsClipped,
    /// Every tool output was replaced by a placeholder.
    ToolOutputsOmitted,
    /// Whole exchanges were dropped, oldest first; the count.
    ExchangesDropped(usize),
}

/// Opening tag of [`ShrinkLevel::coverage_note`].
const COVERAGE_TAG: &str = "<summary_coverage";

/// `summary` as seeded into a handoff successor of `previous`.
///
/// A summary carrying a [`ShrinkLevel::coverage_note`] points at a transcript
/// the successor cannot read: `session_history` reads only the calling
/// session. The successor is told so, and that the missing material has to
/// be brought forward by an operator authorized to replay `previous`.
/// Other summaries are returned as they are.
pub fn for_handoff(summary: String, previous: &str) -> String {
    if !summary.contains(COVERAGE_TAG) {
        return summary;
    }
    format!(
        "{summary}\n\n<handoff_coverage source_session=\"{previous}\">\n\
         This summary was carried over from session {previous}. Its transcript is not \
         readable from this session: `session_history` here searches only this session. \
         Do not assume the material the summary is missing can be recovered; if you need it, \
         say so and ask an operator authorized to replay session {previous} to bring the \
         relevant evidence forward.\n</handoff_coverage>"
    )
}

impl ShrinkLevel {
    /// A note for a summary written from a history shortened this far: what
    /// its writer did not see, and that the stored transcript of the session
    /// that wrote it still holds it. `None` for a history sent whole.
    /// A handoff successor gets [`for_handoff`] on top.
    pub(crate) fn coverage_note(self) -> Option<String> {
        let unseen = match self {
            Self::Whole => return None,
            Self::ToolOutputsClipped => {
                "long tool outputs were cut to their head and tail".to_string()
            }
            Self::ToolOutputsOmitted => "tool outputs were omitted".to_string(),
            Self::ExchangesDropped(count) => format!(
                "tool outputs were omitted and the {count} oldest exchange(s) were left out"
            ),
        };
        Some(format!(
            "<summary_coverage note=\"this summary was written from a shortened history\">\n\
             To fit the summarizing model's context window, {unseen}. Decisions, evidence and \
             verification results from that material may be missing above. The full transcript \
             is still stored with the session this summary was written in: in that session, \
             retrieve it with `session_history` before relying on anything this summary does \
             not state.\n</summary_coverage>"
        ))
    }
}

/// A history as it will be sent, and how it got that way.
#[derive(Debug)]
pub(crate) struct Shrunk {
    pub messages: Vec<AgentMessage>,
    pub level: ShrinkLevel,
    /// Its size with the margin; above the target when nothing more could go.
    pub tokens: usize,
}

/// `text` cut to `max_chars` characters from its start and end.
fn clip_middle(text: &str, max_chars: usize) -> Option<String> {
    let total = text.chars().count();
    if total <= max_chars {
        return None;
    }
    let half = max_chars / 2;
    let head: String = text.chars().take(half).collect();
    let tail: String = text.chars().skip(total - half).collect();
    Some(format!(
        "{head}\n[... {} characters omitted ...]\n{tail}",
        total - 2 * half
    ))
}

fn clip_tool_outputs(messages: &mut [AgentMessage]) {
    for message in messages {
        for part in &mut message.parts {
            let MessagePart::ToolResult {
                content,
                compacted_at: None,
                ..
            } = part
            else {
                continue;
            };
            for piece in content {
                if let ToolResultPart::Text { text } = piece
                    && let Some(clipped) = clip_middle(text, TOOL_CLIP_CHARS)
                {
                    *text = clipped;
                }
            }
        }
    }
}

fn omit_tool_outputs(messages: &mut [AgentMessage]) {
    for message in messages {
        for part in &mut message.parts {
            if let MessagePart::ToolResult { compacted_at, .. } = part
                && compacted_at.is_none()
            {
                // Any timestamp marks the result as pruned: the request
                // carries the pruning placeholder instead of its content.
                *compacted_at = Some(0);
            }
        }
    }
}

/// Where each exchange after the leading summary starts: a user turn (a user
/// message that is not a tool result, a notice or a tool record, as the
/// run's history counts user turns) at
/// which every earlier tool call has its result. Dropping everything before
/// such a message never parts a call from its result.
///
/// A prompt is usually stored as [`MessagePart::Prompt`], but user turns held
/// as plain text (wait completions, older histories) start exchanges too.
fn exchange_starts(messages: &[AgentMessage]) -> (usize, Vec<usize>) {
    let summary_end = messages
        .iter()
        .position(|message| {
            message
                .parts
                .iter()
                .any(|part| matches!(part, MessagePart::Compaction { .. }))
        })
        .map_or(0, |at| at + 1);
    let mut open_calls: HashSet<&str> = HashSet::new();
    let mut starts = Vec::new();
    for (at, message) in messages.iter().enumerate().skip(summary_end) {
        if open_calls.is_empty() && is_user_turn(message) {
            starts.push(at);
        }
        for part in &message.parts {
            match part {
                MessagePart::ToolUse(call) => {
                    open_calls.insert(call.id.as_str());
                }
                MessagePart::ToolResult { call_id, .. } => {
                    open_calls.remove(call_id.as_str());
                }
                _ => {}
            }
        }
    }
    (summary_end, starts)
}

/// A message the user (or the harness on the user's behalf) sent as a turn:
/// user role, not a tool result, and not only notices or tool records.
fn is_user_turn(message: &AgentMessage) -> bool {
    message.role == ChatRole::User
        && message.parts.iter().any(|part| {
            !matches!(
                part,
                MessagePart::Notice { .. } | MessagePart::Compaction { .. }
            ) && !part.is_tool_record()
        })
        && !message
            .parts
            .iter()
            .any(|part| matches!(part, MessagePart::ToolResult { .. }))
}

/// `messages` shortened until the request they make is at most `target`
/// tokens, with `margin` on the estimate and `overhead` tokens for what is
/// added to the history (the summary prompt).
///
/// Returns the shortest form that fits. When even the last level does not,
/// that last level is returned and `tokens` says by how much.
///
/// # Errors
///
/// Fails when a stored message cannot be converted to a request.
pub(crate) fn shrink(
    messages: &[AgentMessage],
    target: usize,
    margin: f64,
    overhead: usize,
    max_prompt_bytes: Option<usize>,
    audio: bool,
) -> Result<Shrunk, PromptContentError> {
    let size = |history: &[AgentMessage]| -> Result<usize, PromptContentError> {
        let estimated = crate::session::pruning::estimate_history_tokens_for_audio(
            history,
            max_prompt_bytes,
            false,
            audio,
        )?;
        Ok(((estimated as f64 * margin).ceil() as usize).saturating_add(overhead))
    };

    let tokens = size(messages)?;
    if tokens <= target {
        return Ok(Shrunk {
            messages: messages.to_vec(),
            level: ShrinkLevel::Whole,
            tokens,
        });
    }

    let mut shortened = messages.to_vec();
    clip_tool_outputs(&mut shortened);
    let tokens = size(&shortened)?;
    if tokens <= target {
        return Ok(Shrunk {
            messages: shortened,
            level: ShrinkLevel::ToolOutputsClipped,
            tokens,
        });
    }

    omit_tool_outputs(&mut shortened);
    let tokens = size(&shortened)?;
    if tokens <= target {
        return Ok(Shrunk {
            messages: shortened,
            level: ShrinkLevel::ToolOutputsOmitted,
            tokens,
        });
    }

    // Drop whole exchanges, oldest first. The size only falls as more go, so
    // the fewest to drop is found by bisection.
    let (summary_end, starts) = exchange_starts(&shortened);
    if starts.len() < 2 {
        return Ok(Shrunk {
            messages: shortened,
            level: ShrinkLevel::ToolOutputsOmitted,
            tokens,
        });
    }
    let kept = |dropped: usize| -> Vec<AgentMessage> {
        let mut kept = shortened[..summary_end].to_vec();
        kept.extend_from_slice(&shortened[starts[dropped]..]);
        kept
    };
    // `dropped` exchanges gone leaves `starts[dropped..]`; the newest stays.
    let (mut low, mut high) = (1, starts.len() - 1);
    while low < high {
        let middle = low + (high - low) / 2;
        if size(&kept(middle))? <= target {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    let messages = kept(low);
    let tokens = size(&messages)?;
    Ok(Shrunk {
        messages,
        level: ShrinkLevel::ExchangesDropped(low),
        tokens,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::protocol::{ContentBlock, TextContent};
    use querymt::chat::ChatRole;

    fn user(text: &str) -> AgentMessage {
        let mut message = AgentMessage::new("s".to_string(), ChatRole::User);
        message.parts = vec![MessagePart::Prompt {
            blocks: vec![ContentBlock::Text(TextContent::new(text))],
        }];
        message
    }

    fn assistant_with_tool_result(output: &str) -> AgentMessage {
        let mut message = AgentMessage::new("s".to_string(), ChatRole::User);
        message.parts = vec![MessagePart::ToolResult {
            call_id: "c".into(),
            content: vec![ToolResultPart::text(output)],
            is_error: false,
            tool_name: Some("read_tool".into()),
            tool_arguments: None,
            compacted_at: None,
        }];
        message
    }

    #[test]
    fn clip_keeps_head_and_tail() {
        let text = format!("{}{}", "a".repeat(5_000), "z".repeat(5_000));
        let clipped = clip_middle(&text, 2_000).unwrap();
        assert!(clipped.starts_with(&"a".repeat(1_000)));
        assert!(clipped.ends_with(&"z".repeat(1_000)));
        assert!(clipped.contains("8000 characters omitted"));
    }

    #[test]
    fn clip_leaves_short_text_and_respects_char_boundaries() {
        assert_eq!(clip_middle("short", 2_000), None);
        let wide = "é".repeat(3_000);
        let clipped = clip_middle(&wide, 2_000).unwrap();
        assert!(clipped.chars().filter(|c| *c == 'é').count() == 2_000);
    }

    #[test]
    fn a_history_that_fits_is_sent_whole() {
        let history = vec![user("hello"), assistant_with_tool_result("ok")];
        let shrunk = shrink(&history, 100_000, 1.15, 100, None, false).unwrap();
        assert_eq!(shrunk.level, ShrinkLevel::Whole);
        assert_eq!(shrunk.messages.len(), 2);
    }

    #[test]
    fn long_tool_outputs_are_cut_first() {
        let big = "line of output\n".repeat(20_000);
        let history = vec![user("read it"), assistant_with_tool_result(&big)];
        let whole = shrink(&history, usize::MAX, 1.0, 0, None, false)
            .unwrap()
            .tokens;

        let shrunk = shrink(&history, whole / 4, 1.0, 0, None, false).unwrap();

        assert_eq!(shrunk.level, ShrinkLevel::ToolOutputsClipped);
        assert!(shrunk.tokens <= whole / 4);
        assert_eq!(shrunk.messages.len(), 2, "no message was dropped");
    }

    #[test]
    fn outputs_are_omitted_when_cutting_is_not_enough() {
        // Many outputs, each cut to 2,000 characters, still add up.
        let mut history = vec![user("go")];
        for _ in 0..40 {
            history.push(assistant_with_tool_result(&"x".repeat(50_000)));
        }
        let clipped = {
            let mut copy = history.clone();
            clip_tool_outputs(&mut copy);
            crate::session::pruning::estimate_history_tokens(&copy, None, false).unwrap()
        };

        let shrunk = shrink(&history, clipped - 1, 1.0, 0, None, false).unwrap();

        assert_eq!(shrunk.level, ShrinkLevel::ToolOutputsOmitted);
    }

    #[test]
    fn oldest_exchanges_go_whole_and_the_newest_stays() {
        let mut history = Vec::new();
        for turn in 0..20 {
            history.push(user(&format!("question {turn} {}", "w ".repeat(2_000))));
            history.push(assistant_with_tool_result("ok"));
        }
        let full = shrink(&history, usize::MAX, 1.0, 0, None, false)
            .unwrap()
            .tokens;

        let shrunk = shrink(&history, full / 3, 1.0, 0, None, false).unwrap();

        let ShrinkLevel::ExchangesDropped(dropped) = shrunk.level else {
            panic!("expected exchanges to be dropped, got {:?}", shrunk.level);
        };
        assert!(dropped >= 1);
        assert!(shrunk.tokens <= full / 3);
        // The history still starts on a user prompt and ends on the last
        // exchange, so no tool result lost its call.
        assert!(matches!(
            shrunk.messages.first().unwrap().parts.first(),
            Some(MessagePart::Prompt { .. })
        ));
        let last = shrunk.messages.last().unwrap();
        assert!(matches!(
            last.parts.first(),
            Some(MessagePart::ToolResult { .. })
        ));
    }

    fn user_text(text: &str) -> AgentMessage {
        let mut message = AgentMessage::new("s".to_string(), ChatRole::User);
        message.parts = vec![MessagePart::Text {
            content: text.to_string(),
        }];
        message
    }

    fn assistant_calling(id: &str) -> AgentMessage {
        let mut message = AgentMessage::new("s".to_string(), ChatRole::Assistant);
        message.parts = vec![MessagePart::ToolUse(querymt::ToolCall {
            id: id.into(),
            call_type: "function".into(),
            function: querymt::FunctionCall {
                name: "read_tool".into(),
                arguments: "{}".into(),
            },
        })];
        message
    }

    #[test]
    fn exchanges_held_as_plain_text_user_turns_are_dropped_too() {
        let mut history = Vec::new();
        for turn in 0..20 {
            history.push(user_text(&format!(
                "question {turn} {}",
                "w ".repeat(2_000)
            )));
            history.push(assistant_with_tool_result("ok"));
        }
        let full = shrink(&history, usize::MAX, 1.0, 0, None, false)
            .unwrap()
            .tokens;

        let shrunk = shrink(&history, full / 3, 1.0, 0, None, false).unwrap();

        assert!(
            matches!(shrunk.level, ShrinkLevel::ExchangesDropped(dropped) if dropped >= 1),
            "got {:?}",
            shrunk.level
        );
        assert!(shrunk.tokens <= full / 3);
    }

    #[test]
    fn no_exchange_starts_while_a_tool_call_awaits_its_result() {
        // A user turn between a call and its result is no place to cut.
        let history = vec![
            user("first"),
            assistant_calling("c"),
            user_text("steer"),
            assistant_with_tool_result("ok"),
            user("second"),
        ];
        let (summary_end, starts) = exchange_starts(&history);
        assert_eq!(summary_end, 0);
        assert_eq!(starts, vec![0, 4]);
    }

    #[test]
    fn a_small_window_keeps_room_for_the_history() {
        let fit = SummaryFit {
            window: 8_192,
            margin: 1.15,
            output_limit: Some(2_048),
            honours_max_tokens: true,
        };
        let usable = context_budget::usable_window(8_192);
        assert_eq!(fit.prompt_target() as u64, usable - usable / 4);
        let reply = fit.reply_cap(fit.prompt_target()).unwrap();
        assert!(fit.prompt_target() as u64 + u64::from(reply) <= 8_192);

        // A short history that fits with its reply is sent as it is.
        let history = vec![user("hello"), assistant_with_tool_result("ok")];
        let shrunk = shrink(&history, fit.prompt_target(), fit.margin, 100, None, false).unwrap();
        assert_eq!(shrunk.level, ShrinkLevel::Whole);
    }

    #[test]
    fn the_prompt_target_reserves_only_the_models_output_limit() {
        let fit = SummaryFit {
            window: 32_000,
            margin: 1.15,
            output_limit: Some(4_096),
            honours_max_tokens: true,
        };
        assert_eq!(
            fit.prompt_target() as u64,
            context_budget::usable_window(32_000) - 4_096
        );
    }

    #[test]
    fn a_single_exchange_is_never_dropped() {
        let history = vec![user(&"w ".repeat(50_000)), assistant_with_tool_result("ok")];
        let shrunk = shrink(&history, 10, 1.0, 0, None, false).unwrap();
        assert_eq!(shrunk.messages.len(), 2);
        assert!(shrunk.tokens > 10, "reports that it still does not fit");
    }

    #[test]
    fn output_options_cap_the_reply_and_fit_it_to_the_room() {
        let fit = SummaryFit {
            window: 100_000,
            margin: 1.15,
            output_limit: None,
            honours_max_tokens: true,
        };
        assert_eq!(
            fit.output_options(10_000).max_tokens,
            Some(SUMMARY_OUTPUT_TOKENS)
        );
        let tight = fit.output_options(90_000).max_tokens.unwrap();
        assert!(tight < SUMMARY_OUTPUT_TOKENS);
        assert!(tight >= context_budget::OUTPUT_MIN);
    }

    #[test]
    fn output_options_respect_the_models_own_limit() {
        let fit = SummaryFit {
            window: 200_000,
            margin: 1.15,
            output_limit: Some(4_096),
            honours_max_tokens: true,
        };
        assert_eq!(fit.output_options(1_000).max_tokens, Some(4_096));
    }

    #[test]
    fn output_options_are_empty_for_a_provider_without_a_per_request_cap() {
        let fit = SummaryFit {
            window: 200_000,
            margin: 1.15,
            output_limit: None,
            honours_max_tokens: false,
        };
        assert!(fit.output_options(1_000).is_empty());
    }

    #[test]
    fn the_prompt_target_leaves_room_for_the_reply() {
        let fit = SummaryFit {
            window: 340_992,
            margin: 1.15,
            output_limit: None,
            honours_max_tokens: true,
        };
        assert_eq!(
            fit.prompt_target() as u64,
            context_budget::usable_window(340_992) - 16_000
        );
        assert_eq!(
            fit.reply_cap(fit.prompt_target()),
            Some(SUMMARY_OUTPUT_TOKENS)
        );
    }

    #[test]
    fn a_prompt_that_fills_the_window_leaves_no_reply() {
        let fit = SummaryFit {
            window: 8_192,
            margin: 1.15,
            output_limit: None,
            honours_max_tokens: true,
        };
        assert_eq!(fit.reply_cap(8_192), Some(0));
    }

    #[test]
    fn only_a_shortened_history_gets_a_coverage_note() {
        assert_eq!(ShrinkLevel::Whole.coverage_note(), None);
        let note = ShrinkLevel::ExchangesDropped(3).coverage_note().unwrap();
        assert!(note.contains("3 oldest exchange(s)"));
        assert!(note.contains("session_history"));
        assert!(note.starts_with(COVERAGE_TAG));
    }

    #[test]
    fn a_handoff_of_a_shortened_summary_names_the_source_and_the_operator() {
        let note = ShrinkLevel::ToolOutputsOmitted.coverage_note().unwrap();
        let seeded = for_handoff(format!("summary\n\n{note}"), "prev-1");
        assert!(seeded.contains("source_session=\"prev-1\""));
        assert!(seeded.contains("not readable from this session"));
        assert!(seeded.contains("authorized to replay session prev-1"));

        assert_eq!(for_handoff("whole".into(), "prev-1"), "whole");
    }

    #[test]
    fn a_provider_without_a_per_request_cap_gets_its_whole_configured_cap_reserved() {
        // A cap above a quarter of the window, which `summary_room` would clip.
        let fit = SummaryFit {
            window: 32_000,
            margin: 1.15,
            output_limit: Some(12_000),
            honours_max_tokens: false,
        };
        let usable = usable_window(32_000);
        assert_eq!(fit.prompt_target() as u64, usable - 12_000);
        // A configured cap above the summary's own is reserved whole.
        let large = SummaryFit {
            window: 200_000,
            output_limit: Some(32_000),
            ..fit
        };
        assert_eq!(
            large.prompt_target() as u64,
            usable_window(200_000) - 32_000
        );
        // Unknown: the summary's cap.
        let unknown = SummaryFit {
            output_limit: None,
            ..large
        };
        assert_eq!(
            unknown.prompt_target() as u64,
            usable_window(200_000) - u64::from(SUMMARY_OUTPUT_TOKENS)
        );
    }

    #[test]
    fn a_cap_that_fills_the_window_leaves_no_prompt_target() {
        let fit = SummaryFit {
            window: 8_192,
            margin: 1.15,
            output_limit: Some(8_192),
            honours_max_tokens: false,
        };
        assert_eq!(fit.prompt_target(), 0);
    }
}
