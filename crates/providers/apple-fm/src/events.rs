//! Shim events -> querymt output, stream chunks and errors (design D8).

use querymt::chat::output::Extensions;
use querymt::chat::{ChatOutput, FinishReason, StreamChunk};
use querymt::error::{LLMError, ProviderErrorKind, ProviderFailure};
use querymt::{FunctionCall, ToolCall};
use serde_json::Value;

use crate::bridge::Event;

/// Output extension holding the files Spotlight returned.
pub const SPOTLIGHT_SOURCES_KEY: &str = "apple_fm.spotlight_sources";

/// Maps an `error` event to a querymt error.
pub fn map_error(kind: &str, message: &str) -> LLMError {
    match kind {
        "context_window" => LLMError::ProviderResponseError(Box::new(ProviderFailure::new(
            ProviderErrorKind::ContextWindowExceeded,
            message,
        ))),
        "rate_limited" => LLMError::RateLimited {
            message: message.to_owned(),
            retry_after_secs: None,
        },
        "invalid_request" => LLMError::InvalidRequest(message.to_owned()),
        "cancelled" => LLMError::Cancelled,
        // `not_ready`, `unavailable`, `provider` and anything unknown.
        _ => LLMError::ProviderError(message.to_owned()),
    }
}

pub fn finish_reason(finish: &str) -> FinishReason {
    match finish {
        "stop" => FinishReason::Stop,
        "length" => FinishReason::Length,
        "content_filter" => FinishReason::ContentFilter,
        "tool_calls" => FinishReason::ToolCalls,
        _ => FinishReason::Other,
    }
}

fn tool_call(id: String, name: String, arguments: String) -> ToolCall {
    ToolCall {
        id,
        call_type: "function".to_owned(),
        function: FunctionCall { name, arguments },
    }
}

/// Collects the events of a non-streaming request into one `ChatOutput`.
#[derive(Default)]
pub struct OutputAssembler {
    deltas: String,
    call: Option<ToolCall>,
}

impl OutputAssembler {
    /// Feeds one event. Returns the finished output or error on the terminal event.
    pub fn push(&mut self, event: Event) -> Option<Result<ChatOutput, LLMError>> {
        match event {
            Event::Delta { text } => {
                self.deltas.push_str(&text);
                None
            }
            Event::ToolCall {
                id,
                name,
                arguments,
            } => {
                // One call per turn: later calls are dropped.
                if self.call.is_none() {
                    self.call = Some(tool_call(id, name, arguments));
                }
                None
            }
            Event::Done {
                finish,
                text,
                sources,
            } => {
                let text = text.unwrap_or_else(|| std::mem::take(&mut self.deltas));
                let reason = finish_reason(&finish);
                if reason == FinishReason::ToolCalls && self.call.is_none() {
                    return Some(Err(LLMError::ProviderError(
                        "the model reported a tool call but none was recorded".to_owned(),
                    )));
                }
                // `usage` stays unset: the framework reports no token counts.
                let mut output = ChatOutput::from_projections(
                    None,
                    Some(text),
                    self.call.take().map(|c| vec![c]),
                    None,
                    Some(reason),
                );
                if !sources.is_empty() {
                    let mut ext = Extensions::new();
                    ext.insert(
                        SPOTLIGHT_SOURCES_KEY.to_owned(),
                        Value::Array(sources.into_iter().map(Value::String).collect()),
                    );
                    output.extensions = ext;
                }
                Some(Ok(output))
            }
            Event::Error { kind, message } => Some(Err(map_error(&kind, &message))),
        }
    }
}

/// Turns events into stream chunks. Sources are not reported when streaming.
#[derive(Default)]
pub struct ChunkMapper {
    saw_call: bool,
}

impl ChunkMapper {
    /// Chunks for one event; `Err` for an `error` event. Empty text is skipped.
    pub fn map(&mut self, event: Event) -> Result<Vec<StreamChunk>, LLMError> {
        Ok(match event {
            Event::Delta { text } if text.is_empty() => Vec::new(),
            Event::Delta { text } => vec![StreamChunk::Text(text)],
            Event::ToolCall {
                id,
                name,
                arguments,
            } => {
                if std::mem::replace(&mut self.saw_call, true) {
                    return Ok(Vec::new());
                }
                vec![
                    StreamChunk::ToolUseStart {
                        index: 0,
                        id: id.clone(),
                        name: name.clone(),
                    },
                    StreamChunk::ToolUseInputDelta {
                        index: 0,
                        partial_json: arguments.clone(),
                    },
                    StreamChunk::ToolUseComplete {
                        index: 0,
                        tool_call: tool_call(id, name, arguments),
                        extensions: Extensions::new(),
                    },
                ]
            }
            Event::Done { finish, .. } => vec![StreamChunk::Done {
                finish_reason: finish_reason(&finish),
            }],
            Event::Error { kind, message } => return Err(map_error(&kind, &message)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_window_exceeded() {
        match map_error("context_window", "too long") {
            LLMError::ProviderResponseError(f) => {
                assert_eq!(f.kind(), ProviderErrorKind::ContextWindowExceeded);
                assert!(!f.kind().is_retryable());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn rate_limit_is_retryable() {
        let e = map_error("rate_limited", "slow down");
        assert!(matches!(e, LLMError::RateLimited { .. }));
    }

    #[test]
    fn unsupported_language() {
        let e = map_error("invalid_request", "The language or locale is not supported");
        assert!(
            matches!(&e, LLMError::InvalidRequest(m) if m.contains("language or locale is not supported"))
        );
    }

    #[test]
    fn wait_timeout_maps_to_not_ready() {
        let e = map_error("not_ready", "The model did not become ready within 5 s");
        assert!(matches!(&e, LLMError::ProviderError(m) if m.contains("did not become ready")));
    }

    #[test]
    fn cancelled_is_a_cancellation_not_a_failure() {
        assert!(matches!(map_error("cancelled", "x"), LLMError::Cancelled));
    }

    #[test]
    fn length_finish_maps_to_length() {
        assert_eq!(finish_reason("length"), FinishReason::Length);
        assert_eq!(finish_reason("content_filter"), FinishReason::ContentFilter);
        assert_eq!(finish_reason("tool_calls"), FinishReason::ToolCalls);
        assert_eq!(finish_reason("stop"), FinishReason::Stop);
        assert_eq!(finish_reason("weird"), FinishReason::Other);
    }

    fn done(finish: &str, text: &str, sources: &[&str]) -> Event {
        Event::Done {
            finish: finish.into(),
            text: Some(text.into()),
            sources: sources.iter().map(|s| (*s).into()).collect(),
        }
    }

    #[test]
    fn no_usage_reported() {
        let out = OutputAssembler::default()
            .push(done("stop", "hi", &[]))
            .unwrap()
            .unwrap();
        assert!(out.usage.is_none());
        assert_eq!(out.finish_reason, Some(FinishReason::Stop));
    }

    #[test]
    fn guardrail_refusal_is_not_an_error() {
        let out = OutputAssembler::default()
            .push(done("content_filter", "partial", &[]))
            .unwrap()
            .unwrap();
        assert_eq!(out.finish_reason, Some(FinishReason::ContentFilter));
        assert_eq!(out.text().as_deref(), Some("partial"));
    }

    #[test]
    fn only_the_first_tool_call_is_kept() {
        let mut a = OutputAssembler::default();
        for (id, name) in [("call_1", "one"), ("call_2", "two")] {
            assert!(
                a.push(Event::ToolCall {
                    id: id.into(),
                    name: name.into(),
                    arguments: "{}".into()
                })
                .is_none()
            );
        }
        let out = a.push(done("tool_calls", "", &[])).unwrap().unwrap();
        let calls: Vec<_> = out.function_calls().collect();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "one");
    }
}
