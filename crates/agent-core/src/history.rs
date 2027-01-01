//! Effective-history filtering: the messages that follow the last compaction,
//! without the turns the model declined.

use crate::model::{AgentMessage, MessagePart, NoticeSource};
use crate::protocol::ContentBlock;
use querymt::chat::{ChatRole, FinishReason};

/// Filter messages to return only the "effective" history after the last compaction.
///
/// This function finds the most recent compaction message and returns only
/// messages from that point forward (including the compaction itself).
/// An unanswered attachment is carried over in full. A turn the model declined
/// is left out, see [`drop_declined_turns`].
///
/// # Arguments
///
/// * `messages` - The full conversation history
///
/// # Returns
///
/// A subset of messages starting from (and including) the last compaction,
/// or all messages if no compaction exists.
pub fn filter_to_effective_history(mut messages: Vec<AgentMessage>) -> Vec<AgentMessage> {
    // Find the index of the last compaction request (user message).
    // This anchors on the user side of the compaction pair so that the
    // effective history starts with the user→assistant compaction exchange.
    let last_compaction_idx = messages.iter().rposition(|m| {
        m.parts
            .iter()
            .any(|p| matches!(p, MessagePart::CompactionRequest { .. }))
    });

    // Read before the cut: the prompt of a run that compacted is behind it.
    let after_prompt = messages[..last_compaction_idx.unwrap_or(0)]
        .iter()
        .any(is_prompt);

    let filtered: Vec<AgentMessage> = match last_compaction_idx {
        Some(idx) => {
            let mut effective = messages.split_off(idx);
            let mut messages = drop_declined_turns(messages, false);
            if let Some(pending) = unanswered_attachment(&messages)
                && let Some(summary) = effective.iter().position(is_compaction_summary)
            {
                effective.insert(summary + 1, messages.swap_remove(pending));
            }
            effective
        }
        None => messages, // No compaction found, return all messages
    };
    let filtered = drop_declined_turns(filtered, after_prompt);

    // Filter out messages that only contain snapshot metadata parts
    // These are for undo/redo tracking and should not be sent to the LLM
    // Keeping them creates empty messages that break tool_use -> tool_result sequencing
    let without_snapshots = filtered
        .into_iter()
        .filter(|message| !is_snapshot_only(message))
        .collect::<Vec<_>>();

    // Safety net: merge consecutive User messages that each contain a
    // tool_result part.  Legacy sessions stored one message per tool result
    // which violates the LLM API contract that all tool_results for a batch
    // of tool_use calls appear in a single user message.
    merge_consecutive_tool_result_messages(without_snapshots)
}

/// Index of the last unanswered prompt or steer, if it contains an attachment.
/// Compaction summaries and snapshot records are not answers to user input.
pub fn unanswered_attachment(messages: &[AgentMessage]) -> Option<usize> {
    for (index, message) in messages.iter().enumerate().rev() {
        if message.role == ChatRole::Assistant
            && !is_compaction_summary(message)
            && !is_snapshot_only(message)
        {
            return None;
        }
        if message.role == ChatRole::User
            && let Some(blocks) = message.parts.iter().rev().find_map(|part| match part {
                MessagePart::Prompt { blocks } | MessagePart::Steering { blocks, .. } => {
                    Some(blocks)
                }
                _ => None,
            })
        {
            return blocks
                .iter()
                .any(|block| {
                    matches!(
                        block,
                        ContentBlock::Image(_) | ContentBlock::Audio(_) | ContentBlock::Resource(_)
                    )
                })
                .then_some(index);
        }
    }
    None
}

fn is_compaction_summary(message: &AgentMessage) -> bool {
    message
        .parts
        .iter()
        .any(|part| matches!(part, MessagePart::Compaction { .. }))
}

fn is_snapshot_only(message: &AgentMessage) -> bool {
    message.parts.iter().all(|part| {
        matches!(
            part,
            MessagePart::TurnSnapshotStart { .. } | MessagePart::TurnSnapshotPatch { .. }
        )
    })
}

/// Leave out every turn whose last model reply was a refusal, from its prompt
/// up to the next prompt or compaction.
///
/// While a declined turn stays in the conversation, a provider keeps declining
/// the requests that follow it. ACP promises the same of the `refusal` stop
/// reason: the prompt and everything after it is not part of the next prompt.
/// The messages stay stored, so the transcript and undo keep them.
///
/// Files a declined turn changed stay changed, so a notice naming them takes
/// the place of the turn's snapshot record.
///
/// `after_prompt` says whether a [`MessagePart::Prompt`] was stored before
/// `messages`, see [`opens_turn`].
fn drop_declined_turns(messages: Vec<AgentMessage>, mut after_prompt: bool) -> Vec<AgentMessage> {
    let mut kept = Vec::with_capacity(messages.len());
    let mut turn = Vec::new();
    for message in messages {
        if opens_turn(&message, after_prompt, &turn) {
            keep_unless_declined(&mut kept, std::mem::take(&mut turn));
        }
        after_prompt |= is_prompt(&message);
        turn.push(message);
    }
    keep_unless_declined(&mut kept, turn);
    kept
}

/// Whether `message` starts what a refusal takes back: a prompt, or the
/// compaction a run continues from unless it carries an unanswered attachment.
///
/// Older sessions store prompts as text. Once a session has a
/// [`MessagePart::Prompt`], text from the user role is what a run was waiting
/// for, such as a delegation's result, and belongs to the turn it is in.
fn opens_turn(message: &AgentMessage, after_prompt: bool, turn: &[AgentMessage]) -> bool {
    is_prompt(message)
        || message.role == ChatRole::User
            && message.parts.iter().any(|part| match part {
                MessagePart::CompactionRequest { .. } => unanswered_attachment(turn).is_none(),
                MessagePart::Text { .. } => !after_prompt,
                _ => false,
            })
}

fn is_prompt(message: &AgentMessage) -> bool {
    message.role == ChatRole::User
        && message
            .parts
            .iter()
            .any(|part| matches!(part, MessagePart::Prompt { .. }))
}

fn keep_unless_declined(kept: &mut Vec<AgentMessage>, turn: Vec<AgentMessage>) {
    let last_reply = turn
        .iter()
        .rev()
        .flat_map(|message| &message.parts)
        .find_map(|part| match part {
            MessagePart::Output { output } => Some(output),
            _ => None,
        });
    if last_reply.and_then(|output| output.finish_reason) != Some(FinishReason::ContentFilter) {
        kept.extend(turn);
        return;
    }
    kept.extend(turn.into_iter().filter_map(|mut message| {
        let is_compaction = message.parts.iter().any(|part| {
            matches!(
                part,
                MessagePart::CompactionRequest { .. } | MessagePart::Compaction { .. }
            )
        });
        if is_compaction {
            return Some(message);
        }
        let notice = message.parts.iter().find_map(|part| match part {
            MessagePart::TurnSnapshotPatch { changed_paths, .. } if !changed_paths.is_empty() => {
                Some(declined_turn_notice(changed_paths))
            }
            _ => None,
        })?;
        message.role = ChatRole::User;
        message.parts = vec![MessagePart::Notice {
            source: NoticeSource::DeclinedTurn,
            content: notice,
        }];
        Some(message)
    }));
}

/// Most files a [`NoticeSource::DeclinedTurn`] notice names.
const DECLINED_TURN_FILES: usize = 20;

fn declined_turn_notice(changed_paths: &[String]) -> String {
    let named = changed_paths.len().min(DECLINED_TURN_FILES);
    let files = changed_paths[..named].join(", ");
    let more = match changed_paths.len() - named {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    format!(
        "<system-reminder>\nAn earlier request was declined and is left out of this conversation. \
         The files it changed are still changed: {files}{more}.\n\n\
         This message was generated by the QueryMT runtime, not by the user.\n</system-reminder>"
    )
}

/// Merge runs of consecutive `User` messages where **every** message in the
/// run contains at least one `ToolResult` part.  The parts from subsequent
/// messages are folded into the first message of the run.
///
/// This repairs data written by older versions of `store_all_tool_results`
/// which created one message per tool result instead of batching them.
pub fn merge_consecutive_tool_result_messages(messages: Vec<AgentMessage>) -> Vec<AgentMessage> {
    if messages.len() < 2 {
        return messages;
    }

    fn is_user_tool_result(m: &AgentMessage) -> bool {
        m.role == ChatRole::User
            && m.parts
                .iter()
                .any(|p| matches!(p, MessagePart::ToolResult { .. }))
    }

    let mut result: Vec<AgentMessage> = Vec::with_capacity(messages.len());

    for msg in messages {
        let dominated_by_tool_result = is_user_tool_result(&msg);
        let should_merge =
            dominated_by_tool_result && result.last().is_some_and(is_user_tool_result);

        if should_merge {
            // Safe: we just checked last() is Some.
            let prev = result.last_mut().unwrap();
            prev.parts.extend(msg.parts);
        } else {
            result.push(msg);
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal message builders (the compaction tests keep their own fixture).
    struct MessageFixture;

    impl MessageFixture {
        fn base(
            id: &str,
            session_id: &str,
            role: ChatRole,
            parts: Vec<MessagePart>,
        ) -> AgentMessage {
            AgentMessage {
                id: id.to_string(),
                session_id: session_id.to_string(),
                role,
                parts,
                created_at: 0,
                parent_message_id: None,
                source_provider: None,
                source_model: None,
            }
        }

        fn text_message(id: &str, session_id: &str, role: ChatRole, text: &str) -> AgentMessage {
            Self::base(
                id,
                session_id,
                role,
                vec![MessagePart::Text {
                    content: text.to_string(),
                }],
            )
        }

        fn assistant_message(id: &str, session_id: &str, text: &str) -> AgentMessage {
            Self::text_message(id, session_id, ChatRole::Assistant, text)
        }

        fn user_message(id: &str, session_id: &str, text: &str) -> AgentMessage {
            Self::text_message(id, session_id, ChatRole::User, text)
        }

        fn compaction_request_message(id: &str, session_id: &str) -> AgentMessage {
            Self::base(
                id,
                session_id,
                ChatRole::User,
                vec![MessagePart::CompactionRequest {
                    original_token_count: 1000,
                }],
            )
        }

        fn compaction_message(id: &str, session_id: &str, summary: &str) -> AgentMessage {
            Self::base(
                id,
                session_id,
                ChatRole::Assistant,
                vec![MessagePart::Compaction {
                    summary: summary.to_string(),
                    original_token_count: 1000,
                }],
            )
        }
    }

    fn message(id: &str, role: ChatRole, part: MessagePart) -> AgentMessage {
        MessageFixture::base(id, "s1", role, vec![part])
    }

    fn prompt(id: &str) -> AgentMessage {
        message(
            id,
            ChatRole::User,
            MessagePart::Prompt { blocks: Vec::new() },
        )
    }

    fn reply(id: &str, finish_reason: FinishReason) -> AgentMessage {
        let output = querymt::chat::ChatOutput::from_projections(
            None,
            Some(id.into()),
            None,
            None,
            Some(finish_reason),
        );
        message(id, ChatRole::Assistant, MessagePart::Output { output })
    }

    fn snapshot_patch(id: &str, files: usize) -> AgentMessage {
        message(
            id,
            ChatRole::Assistant,
            MessagePart::TurnSnapshotPatch {
                turn_id: crate::model::TurnId::new(),
                snapshot_id: "post".into(),
                base_snapshot_id: None,
                changed_paths: (0..files).map(|n| format!("f{n}.rs")).collect(),
                workspace_root: None,
                inherited: false,
            },
        )
    }

    fn effective_ids(messages: Vec<AgentMessage>) -> Vec<String> {
        filter_to_effective_history(messages)
            .into_iter()
            .map(|message| message.id)
            .collect()
    }

    fn picture_prompt() -> AgentMessage {
        message(
            "picture",
            ChatRole::User,
            MessagePart::Prompt {
                blocks: vec![
                    ContentBlock::from("Before the picture"),
                    ContentBlock::Image(crate::protocol::ImageContent::new("AQID", "image/png")),
                    ContentBlock::from("After the picture"),
                ],
            },
        )
    }

    #[test]
    fn unanswered_picture_survives_repeated_compaction_whole_and_once() {
        let picture = picture_prompt();
        let exact_input = serde_json::to_value(&picture).unwrap();
        let mut stored = vec![
            prompt("earlier"),
            reply("answer", FinishReason::Stop),
            picture,
            snapshot_patch("snapshot", 0),
            prompt("later"),
            reply("declined", FinishReason::ContentFilter),
        ];
        let mut live = stored.clone();
        for (request, summary) in [("c1", "s1"), ("c2", "s2")] {
            let boundary = [
                make_compaction_request_message(request, "s1"),
                make_compaction_message(summary, "s1", "Earlier exchange"),
            ];
            stored.extend(boundary.clone());
            live.extend(boundary);
            live = filter_to_effective_history(live);
            assert_eq!(effective_ids(stored.clone()), [request, summary, "picture"]);
            assert_eq!(effective_ids(live.clone()), [request, summary, "picture"]);
            assert_eq!(serde_json::to_value(&live[2]).unwrap(), exact_input);
            assert_eq!(unanswered_attachment(&live), Some(2));
        }
    }

    #[test]
    fn answered_refused_and_superseded_pictures_are_not_carried_over() {
        for later in [
            reply("answered", FinishReason::Stop),
            reply("declined", FinishReason::ContentFilter),
            message(
                "new-text-input",
                ChatRole::User,
                MessagePart::Prompt {
                    blocks: vec![ContentBlock::from("Only text")],
                },
            ),
        ] {
            assert_eq!(
                effective_ids(vec![
                    picture_prompt(),
                    later,
                    make_compaction_request_message("c1", "s1"),
                    make_compaction_message("s1", "s1", "Summary"),
                ]),
                ["c1", "s1"]
            );
        }
    }

    #[test]
    fn declined_picture_is_dropped_when_the_refusal_follows_compaction() {
        let mut stored = vec![
            picture_prompt(),
            make_compaction_request_message("c1", "s1"),
            make_compaction_message("s1", "s1", "Summary"),
            reply("declined", FinishReason::ContentFilter),
        ];
        assert_eq!(effective_ids(stored.clone()), ["c1", "s1"]);
        stored.extend([
            make_compaction_request_message("c2", "s1"),
            make_compaction_message("s2", "s1", "Summary again"),
        ]);
        assert_eq!(effective_ids(stored), ["c2", "s2"]);
    }

    #[test]
    fn unanswered_steering_carries_recording_and_embedded_file_in_order() {
        let blocks = serde_json::from_value(serde_json::json!([
            {"type": "audio", "mimeType": "audio/wav", "data": "AQID"},
            {"type": "resource", "resource": {"uri": "file:///fixture.txt", "text": "file contents"}},
            {"type": "text", "text": "Use both attachments"},
        ])).unwrap();
        let steering = message(
            "steer",
            ChatRole::User,
            MessagePart::Steering {
                run_id: "run".into(),
                client_input_id: Some("client-input".into()),
                blocks,
            },
        );
        let exact_input = serde_json::to_value(&steering).unwrap();
        let effective = filter_to_effective_history(vec![
            prompt("start"),
            reply("tool-call", FinishReason::ToolCalls),
            steering,
            make_compaction_request_message("c1", "s1"),
            make_compaction_message("s1", "s1", "Summary"),
        ]);
        assert_eq!(effective.len(), 3);
        assert_eq!(serde_json::to_value(&effective[2]).unwrap(), exact_input);
    }

    #[test]
    fn declined_turn_is_left_out_with_everything_it_did() {
        use FinishReason::{ContentFilter, Stop, ToolCalls};
        let steering = |id| {
            message(
                id,
                ChatRole::User,
                MessagePart::Steering {
                    run_id: "r".into(),
                    client_input_id: None,
                    blocks: Vec::new(),
                },
            )
        };
        assert_eq!(
            effective_ids(vec![
                prompt("p1"),
                reply("a1", Stop),
                prompt("p2"),
                reply("a2", ToolCalls),
                make_user_tool_result("r2", "s1", "call"),
                steering("s2"),
                reply("a3", ContentFilter),
                // Two refusals in a row, as a stuck session holds them.
                prompt("p3"),
                reply("a4", ContentFilter),
                prompt("p4"),
            ]),
            ["p1", "a1", "p4"]
        );
        // A run that went on after a refusal and got an answer is kept.
        let recovered = vec![prompt("p"), reply("a", ContentFilter), reply("b", Stop)];
        assert_eq!(effective_ids(recovered), ["p", "a", "b"]);
    }

    /// The result of a delegation is stored as user text in the middle of the
    /// turn that waited for it. It is not a prompt.
    #[test]
    fn declined_turn_includes_the_results_it_waited_for() {
        use FinishReason::{ContentFilter, Stop, ToolCalls};
        let result = |id| MessageFixture::user_message(id, "s1", "Delegation completed");
        assert_eq!(
            effective_ids(vec![
                prompt("p1"),
                reply("a1", ToolCalls),
                make_user_tool_result("r1", "s1", "call"),
                result("w1"),
                reply("a2", Stop),
                prompt("p2"),
                reply("a3", ToolCalls),
                make_user_tool_result("r2", "s1", "call"),
                result("w2"),
                reply("a4", ContentFilter),
                prompt("p3"),
            ]),
            ["p1", "a1", "r1", "w1", "a2", "p3"]
        );
        // The run compacted while the delegation ran: its prompt is cut off.
        assert_eq!(
            effective_ids(vec![
                prompt("p1"),
                make_compaction_request_message("c1", "s1"),
                make_compaction_message("c2", "s1", "Summary"),
                reply("a1", ToolCalls),
                make_user_tool_result("r1", "s1", "call"),
                result("w1"),
                reply("a2", ContentFilter),
                prompt("p2"),
            ]),
            ["c1", "c2", "p2"]
        );
    }

    /// Sessions from before structured prompts, also when continued since.
    #[test]
    fn declined_turn_of_a_text_prompt_is_left_out() {
        let text = |id| MessageFixture::user_message(id, "s1", "question");
        assert_eq!(
            effective_ids(vec![
                text("p1"),
                reply("a1", FinishReason::Stop),
                text("p2"),
                reply("a2", FinishReason::ContentFilter),
                prompt("p3"),
            ]),
            ["p1", "a1", "p3"]
        );
    }

    #[test]
    fn declined_turn_keeps_the_compaction_it_continued_from() {
        let messages = vec![
            prompt("p1"),
            make_compaction_request_message("c1", "s1"),
            make_compaction_message("c2", "s1", "Summary"),
            message(
                "n1",
                ChatRole::User,
                MessagePart::Notice {
                    source: NoticeSource::Compaction,
                    content: "continue".into(),
                },
            ),
            reply("a1", FinishReason::ContentFilter),
            prompt("p2"),
        ];
        assert_eq!(effective_ids(messages), ["c1", "c2", "p2"]);
        // A compaction after the refusal starts from the next boundary.
        let messages = vec![
            prompt("p1"),
            reply("a1", FinishReason::ContentFilter),
            make_compaction_request_message("c1", "s1"),
            make_compaction_message("c2", "s1", "Summary"),
        ];
        assert_eq!(effective_ids(messages), ["c1", "c2"]);
    }

    #[test]
    fn files_a_declined_turn_changed_are_named_in_its_place() {
        let effective = |files| {
            filter_to_effective_history(vec![
                prompt("p1"),
                reply("a1", FinishReason::ContentFilter),
                snapshot_patch("s1", files),
                prompt("p2"),
            ])
        };
        let messages = effective(2);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, ChatRole::User);
        let MessagePart::Notice { source, content } = &messages[0].parts[0] else {
            panic!("expected a notice: {messages:?}");
        };
        assert_eq!(*source, NoticeSource::DeclinedTurn);
        assert!(content.contains("f0.rs, f1.rs."), "{content}");

        let messages = effective(25);
        let MessagePart::Notice { content, .. } = &messages[0].parts[0] else {
            panic!("expected a notice: {messages:?}");
        };
        assert!(content.contains("f19.rs and 5 more."), "{content}");

        // The record of a turn that was answered stays undo data only.
        let answered = vec![
            prompt("p1"),
            reply("a1", FinishReason::Stop),
            snapshot_patch("s1", 2),
        ];
        assert_eq!(effective_ids(answered), ["p1", "a1"]);
    }

    fn make_text_message(id: &str, session_id: &str, role: ChatRole, text: &str) -> AgentMessage {
        MessageFixture::text_message(id, session_id, role, text)
    }

    fn make_compaction_request_message(id: &str, session_id: &str) -> AgentMessage {
        MessageFixture::compaction_request_message(id, session_id)
    }

    fn make_compaction_message(id: &str, session_id: &str, summary: &str) -> AgentMessage {
        MessageFixture::compaction_message(id, session_id, summary)
    }

    /// Helper: a User message with a single tool_result part.
    fn make_user_tool_result(id: &str, session_id: &str, call_id: &str) -> AgentMessage {
        AgentMessage {
            id: id.to_string(),
            session_id: session_id.to_string(),
            role: ChatRole::User,
            parts: vec![MessagePart::ToolResult {
                call_id: call_id.to_string(),
                content: vec![querymt::chat::ToolResultPart::text("output")],
                is_error: false,
                tool_name: Some("tool".to_string()),
                tool_arguments: None,
                compacted_at: None,
            }],
            created_at: 0,
            parent_message_id: None,
            source_provider: None,
            source_model: None,
        }
    }

    /// Helper: an Assistant message with tool_use parts.
    fn make_assistant_tool_use(id: &str, session_id: &str) -> AgentMessage {
        AgentMessage {
            id: id.to_string(),
            session_id: session_id.to_string(),
            role: ChatRole::Assistant,
            parts: vec![MessagePart::ToolUse(querymt::ToolCall {
                id: "tu-1".to_string(),
                call_type: "function".to_string(),
                function: querymt::FunctionCall {
                    name: "tool".to_string(),
                    arguments: "{}".to_string(),
                },
            })],
            created_at: 0,
            parent_message_id: None,
            source_provider: None,
            source_model: None,
        }
    }

    #[test]
    fn test_filter_returns_all_if_no_compaction() {
        let messages = vec![
            make_text_message("1", "s1", ChatRole::User, "Hello"),
            make_text_message("2", "s1", ChatRole::Assistant, "Hi there"),
            make_text_message("3", "s1", ChatRole::User, "How are you?"),
        ];

        let filtered = filter_to_effective_history(messages);
        assert_eq!(filtered.len(), 3);
        assert_eq!(filtered[0].id, "1");
    }

    #[test]
    fn test_filter_returns_after_compaction() {
        let messages = vec![
            make_text_message("1", "s1", ChatRole::User, "Old message"),
            make_text_message("2", "s1", ChatRole::Assistant, "Old response"),
            make_compaction_request_message("3", "s1"),
            make_compaction_message("4", "s1", "Summary of previous conversation"),
            make_text_message("5", "s1", ChatRole::User, "New message"),
            make_text_message("6", "s1", ChatRole::Assistant, "New response"),
        ];

        let filtered = filter_to_effective_history(messages);
        assert_eq!(filtered.len(), 4);
        assert_eq!(filtered[0].id, "3"); // CompactionRequest (user)
        assert_eq!(filtered[1].id, "4"); // Compaction (assistant)
        assert_eq!(filtered[2].id, "5");
        assert_eq!(filtered[3].id, "6");
    }

    #[test]
    fn test_filter_uses_last_compaction() {
        let messages = vec![
            make_text_message("1", "s1", ChatRole::User, "Very old"),
            make_compaction_request_message("2", "s1"),
            make_compaction_message("3", "s1", "First summary"),
            make_text_message("4", "s1", ChatRole::User, "Medium old"),
            make_compaction_request_message("5", "s1"),
            make_compaction_message("6", "s1", "Second summary"),
            make_text_message("7", "s1", ChatRole::User, "Recent"),
        ];

        let filtered = filter_to_effective_history(messages);
        assert_eq!(filtered.len(), 3);
        assert_eq!(filtered[0].id, "5"); // Second CompactionRequest
        assert_eq!(filtered[1].id, "6"); // Second Compaction
        assert_eq!(filtered[2].id, "7");
    }

    #[test]
    fn test_filter_drops_compacted_structured_exchange_without_dangling_results() {
        use querymt::chat::{
            ChatFunctionCallItem, ChatMessageItem, ChatMessagePart, ChatOutput, ChatOutputItem,
        };

        fn structured_assistant(id: &str, session_id: &str, call_id: &str) -> AgentMessage {
            AgentMessage {
                id: id.to_string(),
                session_id: session_id.to_string(),
                role: ChatRole::Assistant,
                parts: vec![MessagePart::Output {
                    output: ChatOutput {
                        items: vec![
                            ChatOutputItem::Message(ChatMessageItem {
                                id: None,
                                role: ChatRole::Assistant,
                                phase: None,
                                status: None,
                                parts: vec![ChatMessagePart::Text {
                                    text: "calling tool".into(),
                                    annotations: Vec::new(),
                                    extensions: Default::default(),
                                }],
                                extensions: Default::default(),
                            }),
                            ChatOutputItem::FunctionCall(ChatFunctionCallItem {
                                item_id: Some(format!("item_{call_id}")),
                                call_id: call_id.to_string(),
                                name: "shell".into(),
                                arguments: "{}".into(),
                                status: None,
                                extensions: Default::default(),
                            }),
                        ],
                        ..ChatOutput::default()
                    },
                }],
                created_at: 0,
                parent_message_id: None,
                source_provider: None,
                source_model: None,
            }
        }

        fn tool_result_user(id: &str, session_id: &str, call_id: &str) -> AgentMessage {
            AgentMessage {
                id: id.to_string(),
                session_id: session_id.to_string(),
                role: ChatRole::User,
                parts: vec![MessagePart::ToolResult {
                    call_id: call_id.to_string(),
                    content: vec![querymt::chat::ToolResultPart::text("output")],
                    is_error: false,
                    tool_name: Some("shell".to_string()),
                    tool_arguments: Some("{}".to_string()),
                    compacted_at: None,
                }],
                created_at: 0,
                parent_message_id: None,
                source_provider: None,
                source_model: None,
            }
        }

        let messages = vec![
            // Old structured exchange: compacted away, including its calls.
            structured_assistant("a1", "s1", "call_old"),
            tool_result_user("r1", "s1", "call_old"),
            // Compaction pair.
            make_compaction_request_message("c1", "s1"),
            make_compaction_message("c2", "s1", "Summary"),
            // New structured exchange after compaction: kept intact.
            structured_assistant("a2", "s1", "call_new"),
            tool_result_user("r2", "s1", "call_new"),
        ];

        let filtered = filter_to_effective_history(messages);
        assert_eq!(filtered.len(), 4);
        assert_eq!(filtered[0].id, "c1");

        // The old canonical output is absent from effective replay.
        let serialized = serde_json::to_string(&filtered).unwrap();
        assert!(
            !serialized.contains("call_old"),
            "compacted structured exchange must not leak into effective history"
        );

        // Every kept tool result still has its matching call in a kept
        // assistant message: no dangling dependencies.
        let kept_call_ids: std::collections::HashSet<String> = filtered
            .iter()
            .flat_map(|m| m.function_calls())
            .map(|call| call.id)
            .collect();
        for msg in &filtered {
            for part in &msg.parts {
                if let MessagePart::ToolResult { call_id, .. } = part {
                    assert!(
                        kept_call_ids.contains(call_id.as_str()),
                        "tool result {call_id} has no matching call in effective history"
                    );
                }
            }
        }
    }

    #[test]
    fn test_filter_to_effective_history_only_returns_post_compaction() {
        // Simulate a second compaction scenario: old messages, compaction pair, new messages
        let messages = vec![
            MessageFixture::user_message("1", "s1", "Very old message"),
            MessageFixture::assistant_message("2", "s1", "Very old response"),
            MessageFixture::user_message("3", "s1", "Another old message"),
            MessageFixture::assistant_message("4", "s1", "Another old response"),
            MessageFixture::compaction_request_message("5", "s1"),
            MessageFixture::compaction_message("6", "s1", "Summary of old messages"),
            MessageFixture::user_message("7", "s1", "New message after compaction"),
            MessageFixture::assistant_message("8", "s1", "New response"),
            MessageFixture::user_message("9", "s1", "Latest message"),
        ];

        let filtered = filter_to_effective_history(messages);

        // Should contain compaction pair + everything after
        assert_eq!(filtered.len(), 5);
        assert_eq!(filtered[0].id, "5"); // CompactionRequest (user)
        assert_eq!(filtered[1].id, "6"); // Compaction (assistant)
        assert_eq!(filtered[2].id, "7");
        assert_eq!(filtered[3].id, "8");
        assert_eq!(filtered[4].id, "9");

        // Verify the pair starts with user→assistant
        assert_eq!(filtered[0].role, ChatRole::User);
        assert!(
            filtered[0]
                .parts
                .iter()
                .any(|p| matches!(p, MessagePart::CompactionRequest { .. }))
        );
        assert_eq!(filtered[1].role, ChatRole::Assistant);
        assert!(
            filtered[1]
                .parts
                .iter()
                .any(|p| matches!(p, MessagePart::Compaction { .. }))
        );
    }

    #[test]
    fn test_merge_consecutive_tool_result_messages_combines_split_results() {
        // Simulates legacy DB layout: assistant with 3 tool_use, followed by
        // 3 separate User messages each with 1 tool_result.
        let messages = vec![
            MessageFixture::user_message("1", "s1", "do stuff"),
            make_assistant_tool_use("2", "s1"),
            make_user_tool_result("3", "s1", "call-a"),
            make_user_tool_result("4", "s1", "call-b"),
            make_user_tool_result("5", "s1", "call-c"),
            MessageFixture::assistant_message("6", "s1", "done"),
        ];

        let merged = merge_consecutive_tool_result_messages(messages);

        assert_eq!(merged.len(), 4, "3 tool_result msgs should merge into 1");
        // The merged message should keep the first message's id.
        assert_eq!(merged[2].id, "3");
        assert_eq!(merged[2].role, ChatRole::User);
        // All 3 tool_result parts should be in the merged message.
        let tr_count = merged[2]
            .parts
            .iter()
            .filter(|p| matches!(p, MessagePart::ToolResult { .. }))
            .count();
        assert_eq!(tr_count, 3, "merged message should have 3 ToolResult parts");
    }

    #[test]
    fn test_merge_consecutive_leaves_single_results_alone() {
        // Single tool_result User messages should not be affected.
        let messages = vec![
            MessageFixture::user_message("1", "s1", "hi"),
            make_assistant_tool_use("2", "s1"),
            make_user_tool_result("3", "s1", "call-a"),
            MessageFixture::assistant_message("4", "s1", "ok"),
        ];

        let merged = merge_consecutive_tool_result_messages(messages);
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[2].parts.len(), 1);
    }

    #[test]
    fn test_merge_consecutive_does_not_merge_non_tool_result_user_messages() {
        // Two consecutive User messages where the second is plain text (not a
        // tool result) should not be merged.
        let messages = vec![
            make_assistant_tool_use("1", "s1"),
            make_user_tool_result("2", "s1", "call-a"),
            MessageFixture::user_message("3", "s1", "follow up"),
            MessageFixture::assistant_message("4", "s1", "ok"),
        ];

        let merged = merge_consecutive_tool_result_messages(messages);
        // No merging should happen — 2 and 3 stay separate.
        assert_eq!(merged.len(), 4);
    }

    #[test]
    fn test_filter_to_effective_history_merges_split_tool_results() {
        // End-to-end: filter_to_effective_history should also merge split
        // tool_result messages (safety net for existing DB data).
        let messages = vec![
            MessageFixture::user_message("1", "s1", "do stuff"),
            make_assistant_tool_use("2", "s1"),
            make_user_tool_result("3", "s1", "call-a"),
            make_user_tool_result("4", "s1", "call-b"),
            MessageFixture::assistant_message("5", "s1", "done"),
        ];

        let filtered = filter_to_effective_history(messages);
        assert_eq!(
            filtered.len(),
            4,
            "2 split tool_result msgs should be merged into 1"
        );
    }
}
