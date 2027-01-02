//! The one place a stored history becomes the messages of a request.
//!
//! [`project_request`] turns stored messages into what one model request, or
//! one compaction request, sends:
//!
//! - a notice becomes user text at its position;
//! - a tool baseline becomes the request's tool list and never a message;
//! - a tool change after the baseline in effect becomes a message when the
//!   provider takes tool changes as messages, and is left out otherwise; a tool
//!   change before that baseline is already part of its list and is left out;
//! - provider-native output is replayed only to the target it came from;
//! - prompt content is cut at the prompt size limit.
//!
//! Nothing else decides how a stored part is sent, so a request built in the
//! middle of a run equals one built from a fresh load of the session.

use crate::model::{AgentMessage, MessagePart, OutputTarget, PromptContentError};
use querymt::chat::{ChatMessage, ChatRole, Tool};
use std::borrow::Cow;

/// Resolve native replay identity for either a foreground or a private request.
pub fn complete_output_target(
    llm: &crate::session::store::LLMConfig,
    provenance: Option<&querymt::chat::ChatOutputProvenance>,
    history: &[AgentMessage],
) -> OutputTarget {
    if let Some(stated) = provenance {
        let mut target = OutputTarget::new(stated.provider.clone(), stated.model.clone())
            .with_protocol(stated.protocol.clone())
            .with_endpoint(stated.endpoint.clone());
        // A declared full identity means unstamped history must replay portably.
        target.fallback_provider_model = false;
        return target;
    }
    let mut target = OutputTarget::new(llm.provider.clone(), llm.model.clone());
    target.protocol.clone_from(&llm.protocol);
    target.endpoint.clone_from(&llm.endpoint);
    if target.endpoint.is_empty() {
        let own = history
            .iter()
            .rev()
            .flat_map(|message| message.parts.iter().rev())
            .find_map(|part| match part {
                MessagePart::Output { output } => output.provenance.as_ref().filter(|origin| {
                    !origin.endpoint.is_empty()
                        && origin.provider == llm.provider
                        && origin.model == llm.model
                }),
                _ => None,
            });
        if let Some(origin) = own {
            target.protocol.clone_from(&origin.protocol);
            target.endpoint.clone_from(&origin.endpoint);
        }
    }
    target
}

/// What a projection is built for.
pub struct RequestTarget<'a> {
    /// Provider, protocol, model and endpoint: decides native replay. `None`
    /// (a compaction request) replays nothing native.
    pub output: Option<&'a OutputTarget>,
    /// Longest prompt content sent, in bytes.
    pub max_prompt_bytes: Option<usize>,
    /// The provider takes tool changes as messages (`tool_updates`).
    pub tool_changes: bool,
}

/// The messages of one request, built from the stored history.
#[derive(Debug)]
pub struct ProjectedRequest<'a> {
    /// The conversation as the provider is sent it.
    pub messages: Vec<ChatMessage>,
    /// The tool list of the baseline in effect, when the provider takes tool
    /// changes and the history holds a baseline.
    pub baseline_tools: Option<&'a [Tool]>,
}

/// The tool baseline in effect in a history: a borrowed view of the most
/// recent stored one.
#[derive(Debug, Clone, Copy)]
pub struct ToolBaselineRef<'a> {
    /// Index of the message that holds it.
    pub at: usize,
    /// The offered tools, in the order the request lists them.
    pub tools: &'a [Tool],
    /// The provider and model it was built for, `provider/model`.
    pub origin: &'a str,
}

/// The most recent tool baseline in `history`. Every question about the
/// baseline in effect (the projection's, the tools offered, the origin check)
/// is answered from this one lookup.
pub fn tool_baseline(history: &[AgentMessage]) -> Option<ToolBaselineRef<'_>> {
    history.iter().enumerate().rev().find_map(|(at, message)| {
        message.parts.iter().rev().find_map(|part| match part {
            MessagePart::ToolBaseline { tools, origin } => {
                Some(ToolBaselineRef { at, tools, origin })
            }
            _ => None,
        })
    })
}

/// What a stored message is, for the question "what does the next request
/// follow".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowKind {
    /// A user prompt (or any user message that is not one of the kinds below).
    Prompt,
    /// A user message holding tool results.
    ToolResults,
    /// A harness-only user message: it holds only notices and hook context.
    /// Never the kind of [`RequestFollows::answered`].
    Notices,
    /// The assistant message of a compaction.
    CompactionSummary,
    /// An assistant reply; `calls` is whether it holds tool calls.
    AssistantReply { calls: bool },
    /// No message, besides tool records (and, for `answered`, notices).
    Empty,
}

/// The message a request answers, in two views. See [`request_follows`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestFollows {
    /// The newest message that is not a tool record.
    pub last: FollowKind,
    /// The newest message that is neither a tool record nor harness-only.
    /// Never [`FollowKind::Notices`].
    pub answered: FollowKind,
}

/// What the next request follows in `history`.
///
/// Scans backwards and skips tool records (a baseline or a tool change is a
/// stored user message that is never sent as one, so its role says nothing
/// about the request). `last` is the newest remaining message; `answered`
/// also skips harness-only user messages (notices and hook context only), so
/// it names the prompt, tool results or summary the request is an answer to.
///
/// `history` must be a run's history or an effective history. Both never hold
/// undo/redo snapshot records; a raw stored history does and must not be
/// passed.
pub fn request_follows(history: &[AgentMessage]) -> RequestFollows {
    let mut last = None;
    for message in history.iter().rev() {
        if message.is_tool_record() {
            continue;
        }
        let kind = follow_kind(message);
        let last = *last.get_or_insert(kind);
        if kind != FollowKind::Notices {
            return RequestFollows {
                last,
                answered: kind,
            };
        }
    }
    RequestFollows {
        last: last.unwrap_or(FollowKind::Empty),
        answered: FollowKind::Empty,
    }
}

fn follow_kind(message: &AgentMessage) -> FollowKind {
    if message.role == ChatRole::Assistant {
        // Calls win over a summary part, so a pending call is never hidden
        // (compaction stores the summary alone, so this is defensive).
        let calls = !message.function_calls().is_empty();
        return if !calls
            && message
                .parts
                .iter()
                .any(|part| matches!(part, MessagePart::Compaction { .. }))
        {
            FollowKind::CompactionSummary
        } else {
            FollowKind::AssistantReply { calls }
        };
    }
    if message
        .parts
        .iter()
        .any(|part| matches!(part, MessagePart::ToolResult { .. }))
    {
        return FollowKind::ToolResults;
    }
    let harness_only = !message.parts.is_empty()
        && message.parts.iter().all(|part| {
            matches!(
                part,
                MessagePart::Notice { .. } | MessagePart::HookContext { .. }
            ) || part.is_tool_record()
        });
    if harness_only {
        FollowKind::Notices
    } else {
        FollowKind::Prompt
    }
}

/// Project `history` for `target`.
///
/// # Errors
///
/// Fails when a stored prompt cannot be converted (for example an invalid
/// attachment).
pub fn project_request<'a>(
    history: &'a [AgentMessage],
    target: &RequestTarget<'_>,
) -> Result<ProjectedRequest<'a>, PromptContentError> {
    let baseline = tool_baseline(history);
    let baseline_at = baseline.map(|baseline| baseline.at);
    let mut messages = Vec::with_capacity(history.len() + 1);
    for (index, stored) in history.iter().enumerate() {
        let keep_changes = target.tool_changes && baseline_at.is_some_and(|at| index > at);
        let keep = |part: &MessagePart| match part {
            MessagePart::ToolBaseline { .. } => false,
            MessagePart::ToolChange { .. } => keep_changes,
            _ => true,
        };
        // Decide before copying: a stored tool record carries the full tool
        // schema list, and in production it is always a message of its own, so
        // it is either skipped or used as stored. Only a message that mixes a
        // dropped record with other parts needs a stripped copy.
        let stored: Cow<'_, AgentMessage> = if stored.parts.iter().all(keep) {
            Cow::Borrowed(stored)
        } else if !stored.parts.iter().any(keep) {
            continue;
        } else {
            let mut copy = stored.clone();
            copy.parts.retain(|part| keep(part));
            Cow::Owned(copy)
        };
        messages.push(
            stored.to_chat_message_with_output_target(target.output, target.max_prompt_bytes)?,
        );
    }
    Ok(ProjectedRequest {
        messages,
        baseline_tools: baseline
            .filter(|_| target.tool_changes)
            .map(|baseline| baseline.tools),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::NoticeSource;
    use querymt::chat::{ChatInputPart, ChatRole};

    fn stored(role: ChatRole, parts: Vec<MessagePart>) -> AgentMessage {
        let mut message = AgentMessage::new("s".into(), role);
        message.parts = parts;
        message
    }

    fn user(text: &str) -> AgentMessage {
        stored(
            ChatRole::User,
            vec![MessagePart::Text {
                content: text.into(),
            }],
        )
    }

    fn tool(name: &str) -> Tool {
        Tool {
            tool_type: "function".into(),
            function: querymt::chat::FunctionTool {
                name: name.into(),
                description: name.into(),
                parameters: serde_json::json!({"type": "object"}),
                strict: None,
            },
        }
    }

    fn baseline(names: &[&str]) -> AgentMessage {
        stored(
            ChatRole::User,
            vec![MessagePart::ToolBaseline {
                tools: names.iter().map(|name| tool(name)).collect(),
                origin: "p/m".into(),
            }],
        )
    }

    fn change(add: &[&str]) -> AgentMessage {
        stored(
            ChatRole::User,
            vec![MessagePart::ToolChange {
                added: add.iter().map(|name| tool(name)).collect(),
                removed: Vec::new(),
            }],
        )
    }

    fn target(tool_changes: bool) -> RequestTarget<'static> {
        RequestTarget {
            output: None,
            max_prompt_bytes: None,
            tool_changes,
        }
    }

    fn notice(text: &str) -> AgentMessage {
        stored(
            ChatRole::User,
            vec![MessagePart::Notice {
                source: NoticeSource::AgentMode,
                content: text.into(),
            }],
        )
    }

    fn hook_context(text: &str) -> AgentMessage {
        stored(
            ChatRole::User,
            vec![MessagePart::HookContext {
                event_name: "e".into(),
                handler_id: "h".into(),
                tool_use_id: None,
                content: text.into(),
            }],
        )
    }

    fn assistant(parts: Vec<MessagePart>) -> AgentMessage {
        stored(ChatRole::Assistant, parts)
    }

    fn assistant_with_call() -> AgentMessage {
        assistant(vec![MessagePart::ToolUse(querymt::ToolCall {
            id: "c1".into(),
            call_type: "function".into(),
            function: querymt::FunctionCall {
                name: "read".into(),
                arguments: "{}".into(),
            },
        })])
    }

    fn tool_results() -> AgentMessage {
        stored(
            ChatRole::User,
            vec![MessagePart::ToolResult {
                call_id: "c1".into(),
                content: Vec::new(),
                is_error: false,
                tool_name: None,
                tool_arguments: None,
                compacted_at: None,
            }],
        )
    }

    fn compaction_pair() -> Vec<AgentMessage> {
        vec![
            stored(
                ChatRole::User,
                vec![MessagePart::CompactionRequest {
                    original_token_count: 1,
                }],
            ),
            assistant(vec![MessagePart::Compaction {
                summary: "sum".into(),
                original_token_count: 1,
            }]),
        ]
    }

    fn follows(history: &[AgentMessage]) -> (FollowKind, FollowKind) {
        let follows = request_follows(history);
        (follows.last, follows.answered)
    }

    #[test]
    fn request_follows_skips_tool_records() {
        let history = vec![user("go"), baseline(&["a"]), change(&["b"])];
        assert_eq!(follows(&history), (FollowKind::Prompt, FollowKind::Prompt));
    }

    #[test]
    fn request_follows_skips_notices_for_answered() {
        let history = vec![user("go"), notice("n"), hook_context("ctx")];
        assert_eq!(follows(&history), (FollowKind::Notices, FollowKind::Prompt));
        // Only harness messages: nothing is answered.
        assert_eq!(
            follows(&[notice("n")]),
            (FollowKind::Notices, FollowKind::Empty)
        );
        // A prompt that also carries a notice is a prompt, not harness-only.
        let mut mixed = user("go");
        mixed.parts.extend(notice("n").parts);
        assert_eq!(follows(&[mixed]), (FollowKind::Prompt, FollowKind::Prompt));
    }

    #[test]
    fn request_follows_compaction_summary() {
        let history = compaction_pair();
        assert_eq!(
            follows(&history),
            (FollowKind::CompactionSummary, FollowKind::CompactionSummary)
        );
        // The compaction request alone is a user turn the summary answers.
        assert_eq!(
            follows(&history[..1]),
            (FollowKind::Prompt, FollowKind::Prompt)
        );
    }

    #[test]
    fn request_follows_compaction_summary_before_a_tool_baseline() {
        let mut history = compaction_pair();
        history.push(baseline(&["a"]));
        assert_eq!(history.last().unwrap().role, ChatRole::User);
        assert_eq!(
            follows(&history),
            (FollowKind::CompactionSummary, FollowKind::CompactionSummary)
        );
    }

    #[test]
    fn request_follows_cards_then_notices() {
        let mut history = compaction_pair();
        history.push(hook_context("cards"));
        history.push(notice("continue"));
        assert_eq!(
            follows(&history),
            (FollowKind::Notices, FollowKind::CompactionSummary)
        );
    }

    #[test]
    fn request_follows_tool_results_with_notice() {
        let history = vec![
            user("go"),
            assistant_with_call(),
            tool_results(),
            notice("n"),
        ];
        assert_eq!(
            follows(&history),
            (FollowKind::Notices, FollowKind::ToolResults)
        );
        // Results and a notice in one message are results.
        let mut combined = tool_results();
        combined.parts.extend(notice("n").parts);
        assert_eq!(
            follows(&[combined]),
            (FollowKind::ToolResults, FollowKind::ToolResults)
        );
    }

    #[test]
    fn request_follows_assistant_with_calls() {
        let history = vec![user("go"), assistant_with_call()];
        assert_eq!(
            follows(&history),
            (
                FollowKind::AssistantReply { calls: true },
                FollowKind::AssistantReply { calls: true }
            )
        );
        let reply = vec![
            user("go"),
            assistant(vec![MessagePart::Text {
                content: "done".into(),
            }]),
        ];
        assert_eq!(
            follows(&reply).0,
            FollowKind::AssistantReply { calls: false }
        );
        // A call next to a summary part is still a pending call.
        let mut summary_with_call = compaction_pair().pop().unwrap();
        summary_with_call.parts.extend(assistant_with_call().parts);
        assert_eq!(
            follows(&[summary_with_call]).0,
            FollowKind::AssistantReply { calls: true }
        );
    }

    #[test]
    fn request_follows_empty_history() {
        assert_eq!(follows(&[]), (FollowKind::Empty, FollowKind::Empty));
        assert_eq!(
            follows(&[baseline(&["a"])]),
            (FollowKind::Empty, FollowKind::Empty)
        );
    }

    #[test]
    fn notice_is_sent_as_user_text() {
        let history = vec![
            user("go"),
            stored(
                ChatRole::User,
                vec![MessagePart::Notice {
                    source: NoticeSource::AgentMode,
                    content: "<mode>plan</mode>".into(),
                }],
            ),
        ];
        for tool_changes in [false, true] {
            let projected = project_request(&history, &target(tool_changes)).unwrap();
            assert_eq!(projected.messages.len(), 2);
            assert_eq!(projected.messages[1].role, ChatRole::User);
            assert_eq!(projected.messages[1].text(), "<mode>plan</mode>");
        }
    }

    #[test]
    fn baseline_is_the_tool_list_and_never_a_message() {
        let history = vec![user("go"), baseline(&["a", "b"]), user("more")];

        let with = project_request(&history, &target(true)).unwrap();
        assert_eq!(with.messages.len(), 2, "no message represents the baseline");
        let names: Vec<_> = with
            .baseline_tools
            .unwrap()
            .iter()
            .map(|tool| tool.function.name.as_str())
            .collect();
        assert_eq!(names, ["a", "b"]);

        let without = project_request(&history, &target(false)).unwrap();
        assert_eq!(without.messages.len(), 2);
        assert!(without.baseline_tools.is_none());
    }

    #[test]
    fn the_baseline_in_effect_is_the_most_recent_one() {
        let history = vec![baseline(&["a"]), user("go"), baseline(&["b"]), user("more")];
        let found = tool_baseline(&history).unwrap();
        assert_eq!(found.at, 2);
        assert_eq!(found.tools.len(), 1);
        assert_eq!(found.tools[0].function.name, "b");
        assert_eq!(found.origin, "p/m");
        assert!(tool_baseline(&[user("go")]).is_none());
    }

    #[test]
    fn tool_changes_follow_the_providers_declaration() {
        let history = vec![
            user("go"),
            change(&["before"]),
            baseline(&["a"]),
            user("more"),
            change(&["late"]),
        ];

        let taking = project_request(&history, &target(true)).unwrap();
        // The change before the baseline is part of its list; the one after
        // it is sent at its position.
        assert_eq!(taking.messages.len(), 3);
        assert!(
            taking.messages[2]
                .input()
                .is_some_and(|parts| { parts.iter().all(ChatInputPart::is_tool_change) })
        );

        let not_taking = project_request(&history, &target(false)).unwrap();
        assert_eq!(not_taking.messages.len(), 2);
    }

    #[test]
    fn a_stored_message_that_cannot_be_converted_fails_the_projection() {
        use crate::protocol::{ContentBlock, ImageContent};
        let invalid = stored(
            ChatRole::User,
            vec![MessagePart::Prompt {
                blocks: vec![ContentBlock::Image(ImageContent::new("%%%", "image/png"))],
            }],
        );

        assert!(project_request(&[invalid], &target(false)).is_err());
    }

    #[test]
    fn a_record_mixed_with_other_parts_is_stripped_and_the_rest_kept() {
        let text = || MessagePart::Text {
            content: "hello".into(),
        };
        // A baseline sharing a message with text: the baseline is always
        // dropped, the text stays.
        let with_baseline = stored(
            ChatRole::User,
            vec![
                MessagePart::ToolBaseline {
                    tools: vec![tool("a")],
                    origin: "p/m".into(),
                },
                text(),
            ],
        );
        for tool_changes in [false, true] {
            let history = vec![with_baseline.clone()];
            let projected = project_request(&history, &target(tool_changes)).unwrap();
            assert_eq!(projected.messages.len(), 1);
            assert_eq!(projected.messages[0].text(), "hello");
            // The stored history is never modified by the projection.
            assert_eq!(history[0].parts.len(), 2);
        }

        // A change after the baseline sharing a message with text: kept only
        // when the provider takes changes.
        let with_change = stored(
            ChatRole::User,
            vec![
                text(),
                MessagePart::ToolChange {
                    added: vec![tool("late")],
                    removed: Vec::new(),
                },
            ],
        );
        let history = vec![baseline(&["a"]), with_change];

        let without = project_request(&history, &target(false)).unwrap();
        assert_eq!(without.messages.len(), 1);
        assert_eq!(without.messages[0].text(), "hello");
        assert!(!without.messages[0].has_tool_change());

        let with = project_request(&history, &target(true)).unwrap();
        assert_eq!(with.messages.len(), 1);
        assert_eq!(with.messages[0].text(), "hello");
        assert!(with.messages[0].has_tool_change());
        assert_eq!(history[1].parts.len(), 2);
    }

    #[test]
    fn change_without_a_baseline_is_not_sent() {
        let history = vec![user("go"), change(&["late"])];
        let projected = project_request(&history, &target(true)).unwrap();
        assert_eq!(projected.messages.len(), 1);
        assert!(projected.baseline_tools.is_none());
    }

    #[test]
    fn a_baseline_has_no_chat_form() {
        // A message that still holds one projects to nothing a provider could
        // mistake for a tool change.
        let chat = baseline(&["a"]).to_chat_message().unwrap();
        assert!(!chat.has_tool_change());
        assert!(chat.input().unwrap().is_empty());
    }

    #[test]
    fn native_output_is_replayed_only_to_its_origin() {
        use querymt::chat::{
            ChatOutput, ChatOutputItem, ChatOutputProvenance, ChatReasoningItem, ChatReasoningPart,
        };
        let output = ChatOutput {
            items: vec![ChatOutputItem::Reasoning(ChatReasoningItem {
                id: Some("rs_1".into()),
                summary: Vec::new(),
                content: vec![ChatReasoningPart::text("thinking")],
                encrypted_content: Some("enc".into()),
                signature: Some("sig".into()),
                status: None,
                extensions: Default::default(),
            })],
            provenance: Some(ChatOutputProvenance {
                provider: "p".into(),
                protocol: "responses".into(),
                model: "m".into(),
                endpoint: "https://example.test".into(),
            }),
            ..ChatOutput::default()
        };
        let history = vec![
            user("go"),
            stored(ChatRole::Assistant, vec![MessagePart::Output { output }]),
        ];
        let reasoning = |request: &ProjectedRequest<'_>| match request.messages[1]
            .output()
            .unwrap()
            .items
            .first()
        {
            Some(ChatOutputItem::Reasoning(item)) => item.clone(),
            other => panic!("expected reasoning, got {other:?}"),
        };

        let origin = OutputTarget::new("p", "m")
            .with_protocol("responses")
            .with_endpoint("https://example.test");
        let native = project_request(
            &history,
            &RequestTarget {
                output: Some(&origin),
                ..target(false)
            },
        )
        .unwrap();
        assert_eq!(reasoning(&native).signature.as_deref(), Some("sig"));
        assert_eq!(reasoning(&native).encrypted_content.as_deref(), Some("enc"));

        let other = OutputTarget::new("p", "other")
            .with_protocol("responses")
            .with_endpoint("https://example.test");
        let portable = project_request(
            &history,
            &RequestTarget {
                output: Some(&other),
                ..target(false)
            },
        )
        .unwrap();
        assert!(reasoning(&portable).signature.is_none());
        assert!(reasoning(&portable).encrypted_content.is_none());
    }
}
