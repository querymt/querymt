//! What the title model is sent, and what it may answer.

use querymt::chat::{ChatMessagePart, ChatOutput, ChatOutputItem, ChatRole};
use querymt_agent_core::history::filter_to_effective_history;
use querymt_agent_core::model::{AgentMessage, MessagePart};
use querymt_agent_core::protocol::ContentBlock;
use std::collections::HashSet;

/// Unicode characters of conversation text in one request.
const MAX_INPUT: usize = 4096;
const RECENT_TURNS: usize = 3;
const MAX_TITLE: usize = 80;

pub(super) type Text = Vec<(ChatRole, String)>;

/// Text of the turn that message `prompt` started.
pub(super) fn of_turn(history: &[AgentMessage], prompt: &str) -> Text {
    let turns = turns(history, &prompts(history));
    let turn = turns.iter().find(|turn| turn[0].id == prompt);
    select(turn.into_iter().copied())
}

/// The part of `history` before message `undone`.
pub(super) fn visible(mut history: Vec<AgentMessage>, undone: Option<&str>) -> Vec<AgentMessage> {
    // An undone prompt that is gone was removed with all that followed it.
    if let Some(at) = undone.and_then(|id| history.iter().position(|m| m.id == id)) {
        history.truncate(at);
    }
    history
}

/// Text of the most recent turns of the full `history`, before message `undone`
/// and after the last compaction.
pub(super) fn recent(history: Vec<AgentMessage>, undone: Option<&str>) -> Text {
    let history = visible(history, undone);
    // Read before the cut: what a message is depends on the prompts before it.
    let prompts = prompts(&history);
    let history = filter_to_effective_history(history);
    let turns = turns(&history, &prompts);
    select(turns.into_iter().rev().take(RECENT_TURNS))
}

/// Ids of the user's prompts in the full `history`. Sessions older than prompt
/// parts hold them as text. After the first prompt part, user text is input
/// that a run injected, such as the report of a delegation.
fn prompts(history: &[AgentMessage]) -> HashSet<String> {
    let mut legacy = true;
    let prompts = history.iter().filter(|message| {
        let mut parts = message.parts.iter();
        message.role == ChatRole::User
            && parts.any(|part| match part {
                MessagePart::Prompt { .. } => {
                    legacy = false;
                    true
                }
                MessagePart::Text { .. } => legacy,
                _ => false,
            })
    });
    prompts.map(|message| message.id.clone()).collect()
}

/// Split `history` at `prompts`.
fn turns<'a>(history: &'a [AgentMessage], prompts: &HashSet<String>) -> Vec<&'a [AgentMessage]> {
    let mut starts: Vec<usize> = (0..history.len())
        .filter(|&i| prompts.contains(&history[i].id))
        .collect();
    starts.push(history.len());
    starts
        .windows(2)
        .map(|range| &history[range[0]..range[1]])
        .collect()
}

/// Fill the budget from `turns`, newest first, and return the text in order.
fn select<'a>(turns: impl Iterator<Item = &'a [AgentMessage]>) -> Text {
    let mut left = MAX_INPUT;
    let mut selected = Vec::new();
    for turn in turns {
        let prompt = take(prompt_text(&turn[0]), &mut left);
        if prompt.is_empty() {
            continue;
        }
        let reply = turn[1..].iter().rev().map(reply_text);
        let reply = reply.into_iter().find(|text| !text.is_empty());
        let reply = take(reply.unwrap_or_default(), &mut left);
        if !reply.is_empty() {
            selected.push((ChatRole::Assistant, reply));
        }
        selected.push((ChatRole::User, prompt));
    }
    selected.reverse();
    selected
}

fn take(text: String, left: &mut usize) -> String {
    let text: String = text.chars().take(*left).collect();
    *left -= text.chars().count();
    text
}

fn join<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    let parts: Vec<_> = parts
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    parts.join("\n")
}

fn prompt_text(message: &AgentMessage) -> String {
    join(message.parts.iter().flat_map(|part| match part {
        MessagePart::Prompt { blocks } => block_text(blocks).collect(),
        MessagePart::Text { content } => vec![content.as_str()],
        _ => Vec::new(),
    }))
}

fn block_text(blocks: &[ContentBlock]) -> impl Iterator<Item = &str> {
    blocks.iter().filter_map(|block| match block {
        ContentBlock::Text(text) => Some(text.text.as_str()),
        _ => None,
    })
}

/// Whether a prompt of `blocks` has text for a title.
pub(super) fn has_text(blocks: &[ContentBlock]) -> bool {
    block_text(blocks).any(|text| !text.trim().is_empty())
}

fn reply_text(message: &AgentMessage) -> String {
    let calls_tool = |part: &MessagePart| matches!(part, MessagePart::ToolUse(_));
    if message.role != ChatRole::Assistant || message.parts.iter().any(calls_tool) {
        return String::new();
    }
    join(message.parts.iter().flat_map(|part| match part {
        MessagePart::Text { content } => vec![content.as_str()],
        MessagePart::Output { output } => answer(output),
        _ => Vec::new(),
    }))
}

/// The text of a finished final answer, without reasoning or commentary.
fn answer(output: &ChatOutput) -> Vec<&str> {
    if !output.is_final_answer() {
        return Vec::new();
    }
    output
        .items
        .iter()
        .filter_map(|item| match item {
            ChatOutputItem::Message(message)
                if message.role == ChatRole::Assistant
                    && matches!(message.phase.as_deref(), None | Some("final_answer")) =>
            {
                Some(&message.parts)
            }
            _ => None,
        })
        .flatten()
        .filter_map(|part| match part {
            ChatMessagePart::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// The title in the model's answer, when it is one plain line of 1 to 80 characters.
pub(super) fn title(output: &ChatOutput) -> Option<String> {
    if output.refusal().is_some() {
        return None;
    }
    let text = answer(output).concat();
    let text = text.trim();
    let title = [
        ('"', '"'),
        ('\'', '\''),
        ('\u{201c}', '\u{201d}'),
        ('\u{2018}', '\u{2019}'),
    ]
    .into_iter()
    .find_map(|(open, close)| text.strip_prefix(open)?.strip_suffix(close))
    .unwrap_or(text)
    .trim();
    let line_break = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    let valid =
        !title.is_empty() && title.chars().count() <= MAX_TITLE && !title.contains(line_break);
    valid.then(|| title.to_owned())
}
