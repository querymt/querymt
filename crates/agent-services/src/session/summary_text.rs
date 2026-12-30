//! Request-scoped context and text for model-written session summaries.

use querymt::chat::{ChatInputPart, ChatMessage, ChatRole, ToolResultPart};
use querymt_agent_core::model::{AgentMessage, MessagePart};
use querymt_agent_core::prompt_text::{render_prompt_for_display, truncate_to_bytes};
use querymt_agent_core::session::domain::{Task, TaskStatus};

/// The run objective followed by hook additions, in one request-scoped user message.
pub fn request_tail(objective: Option<&str>, additional_context: &[String]) -> Option<ChatMessage> {
    let mut parts = objective
        .into_iter()
        .map(str::to_owned)
        .chain(additional_context.iter().cloned())
        .filter(|text| !text.trim().is_empty());
    let first = parts.next()?;
    let mut tail = ChatMessage::user().text(first).build();
    for part in parts {
        tail.push_input_part(ChatInputPart::text(part));
    }
    Some(tail)
}

/// Default handoff prompt; the user's own request is appended by [`original_task_section`].
pub const COMPACTION_PROMPT: &str = r#"Stop work. Write only a concise handoff brief for continuing our conversation; do not call tools.
This brief will replace the conversation history. Write it for the work that remains, not as a narrative of what happened. Record:
1. Objective - one line describing the required result, including user constraints and preferences that must persist.
2. Established facts - exact paths, relevant symbols or commands, observed values, and important errors/output. Separate verified observations from unverified ideas.
3. Applied changes - each changed or created file, what changed, and whether it was verified.
4. Verification - exact checks run, their outcomes, failures, obstacles, and workarounds.
5. Dead ends - failed approaches that should not be repeated.
6. Remaining plan - outstanding subgoals in execution order, the immediate next command or edit, and the condition for completion.

If needed output was cleared or truncated, name the `session_history` call_id or a narrow command to retrieve it. Do not invent observations."#;

/// The compaction prompt, extended with the user's focus instructions when given.
pub fn compaction_prompt(instructions: Option<&str>) -> String {
    match instructions.map(str::trim).filter(|s| !s.is_empty()) {
        Some(focus) => format!(
            "{COMPACTION_PROMPT}\n\nThe user asked for this summary to follow these additional instructions. Honor them while still covering the sections above:\n<user_focus>\n{focus}\n</user_focus>"
        ),
        None => COMPACTION_PROMPT.to_string(),
    }
}

/// The active task's identifier, deliverable and acceptance criteria, verbatim,
/// for appending to a compaction summary.
///
/// With the run objective off by default, compaction is the one place that can
/// lose these. Returns `None` when there is no active task, or it has neither a
/// deliverable nor acceptance criteria.
pub fn active_task_section(task: Option<&Task>) -> Option<String> {
    let task = task.filter(|task| task.status == TaskStatus::Active)?;
    let deliverable = task
        .expected_deliverable
        .as_deref()
        .filter(|s| !s.is_empty());
    let criteria = task
        .acceptance_criteria
        .as_deref()
        .filter(|s| !s.is_empty());
    if deliverable.is_none() && criteria.is_none() {
        return None;
    }
    let mut lines = vec![format!("Task: {}", task.public_id)];
    if let Some(deliverable) = deliverable {
        lines.push(format!("Deliverable: {deliverable}"));
    }
    if let Some(criteria) = criteria {
        lines.push(format!("Acceptance criteria: {criteria}"));
    }
    Some(format!(
        "<active_task note=\"verbatim, still in force after this summary\">\n{}\n</active_task>",
        lines.join("\n")
    ))
}

/// `text` cut to `max_chars` characters from its start and end.
pub fn clip_middle(text: &str, max_chars: usize) -> Option<String> {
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

/// Clips long tool text in a projected history without changing attachments.
pub fn clip_tool_outputs(messages: &mut [AgentMessage]) {
    const TOOL_CLIP_CHARS: usize = 2_000;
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

/// Marks tool results in a projected history to use the pruning placeholder.
pub fn omit_tool_outputs(messages: &mut [AgentMessage]) {
    for message in messages {
        for part in &mut message.parts {
            if let MessagePart::ToolResult { compacted_at, .. } = part
                && compacted_at.is_none()
            {
                *compacted_at = Some(0);
            }
        }
    }
}

/// Find the starts of whole exchanges after any leading summary. Never split
/// an outstanding tool call from its result.
pub fn exchange_starts(messages: &[AgentMessage]) -> (usize, Vec<usize>) {
    let summary_end = messages
        .iter()
        .position(|message| {
            message
                .parts
                .iter()
                .any(|part| matches!(part, MessagePart::Compaction { .. }))
        })
        .map_or(0, |at| at + 1);
    let mut open_calls = std::collections::HashSet::new();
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

/// Upper bound on the verbatim user prompts carried across a compaction.
const ORIGINAL_TASK_MAX_BYTES: usize = 16 * 1024;
/// Most recent user prompts carried across a compaction.
const ORIGINAL_TASK_MAX_PROMPTS: usize = 3;

/// The user's recent prompts, verbatim, for appending to a compaction summary.
///
/// Compaction drops everything before it, so without this the user's actual
/// request survives only if the model happens to restate it. Returns `None`
/// when `messages` hold no user prompt with text (for example when compacting
/// an earlier summary only, which already carries the task).
pub fn original_task_section(messages: &[AgentMessage]) -> Option<String> {
    let mut prompts: Vec<String> = Vec::new();
    let mut remaining = ORIGINAL_TASK_MAX_BYTES;
    for message in messages.iter().rev() {
        if message.role != ChatRole::User {
            continue;
        }
        for part in message.parts.iter().rev() {
            let MessagePart::Prompt { blocks } = part else {
                continue;
            };
            let text = render_prompt_for_display(blocks);
            if text.is_empty() {
                continue;
            }
            if remaining == 0 || prompts.len() >= ORIGINAL_TASK_MAX_PROMPTS {
                break;
            }
            let text = truncate_to_bytes(&text, remaining);
            remaining = remaining.saturating_sub(text.len());
            prompts.push(text);
        }
        if remaining == 0 || prompts.len() >= ORIGINAL_TASK_MAX_PROMPTS {
            break;
        }
    }
    if prompts.is_empty() {
        return None;
    }
    prompts.reverse();
    let body = prompts
        .iter()
        .map(|p| format!("<user_prompt>\n{p}\n</user_prompt>"))
        .collect::<Vec<_>>()
        .join("\n");
    Some(format!(
        "<original_task note=\"verbatim user prompts before this summary, oldest first\">\n{body}\n</original_task>"
    ))
}

/// How far a history was shortened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShrinkLevel {
    /// It fit as it was.
    Whole,
    /// Long tool outputs were cut.
    ToolOutputsClipped,
    /// Every tool output was replaced by a placeholder.
    ToolOutputsOmitted,
    /// Whole exchanges were dropped, oldest first; the count.
    ExchangesDropped(usize),
}
impl ShrinkLevel {
    /// A note for a summary written from a history shortened this far: what
    /// its writer did not see, and that the stored transcript of the session
    /// that wrote it still holds it. `None` for a history sent whole.
    /// A handoff successor gets an additional source notice.
    pub fn coverage_note(self) -> Option<String> {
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
pub struct Shrunk<T> {
    pub messages: T,
    pub level: ShrinkLevel,
    /// Its size with the margin; above the target when nothing more could go.
    pub tokens: usize,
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
pub async fn shrink_with<T, E, F: Future<Output = Result<(usize, T), E>>>(
    messages: &[AgentMessage],
    target: usize,
    margin: f64,
    overhead: usize,
    estimate: impl Fn(&[AgentMessage]) -> F,
) -> Result<Shrunk<T>, E> {
    let size = |history: &[AgentMessage]| {
        let pending = estimate(history);
        async move {
            pending.await.map(|(tokens, request)| {
                (
                    ((tokens as f64 * margin).ceil() as usize).saturating_add(overhead),
                    request,
                )
            })
        }
    };

    let (tokens, request) = size(messages).await?;
    if tokens <= target {
        return Ok(Shrunk {
            messages: request,
            level: ShrinkLevel::Whole,
            tokens,
        });
    }

    let mut shortened = messages.to_vec();
    clip_tool_outputs(&mut shortened);
    let (tokens, request) = size(&shortened).await?;
    if tokens <= target {
        return Ok(Shrunk {
            messages: request,
            level: ShrinkLevel::ToolOutputsClipped,
            tokens,
        });
    }

    omit_tool_outputs(&mut shortened);
    let (tokens, request) = size(&shortened).await?;
    if tokens <= target {
        return Ok(Shrunk {
            messages: request,
            level: ShrinkLevel::ToolOutputsOmitted,
            tokens,
        });
    }

    // Drop whole exchanges, oldest first. The size only falls as more go, so
    // the fewest to drop is found by bisection.
    let (summary_end, starts) = exchange_starts(&shortened);
    if starts.len() < 2 {
        return Ok(Shrunk {
            messages: request,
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
        if size(&kept(middle)).await?.0 <= target {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    let (tokens, messages) = size(&kept(low)).await?;
    Ok(Shrunk {
        messages,
        level: ShrinkLevel::ExchangesDropped(low),
        tokens,
    })
}
