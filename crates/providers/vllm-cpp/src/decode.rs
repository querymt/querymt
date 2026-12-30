//! Native stream events to `StreamChunk`s, and the finish rule (design D15, D22).
//!
//! The native callback receives four kinds of event, checked in this order: the
//! terminal empty event (`finished = true`), a keep-alive frame (`:`), a JSON chunk
//! with a `choices` entry, and a JSON chunk with empty `choices` and `usage`.
//! Anything else is a response-format error.

use std::collections::{BTreeMap, HashSet};

use querymt::chat::{
    ChatMessagePartDelta, ChatOutputStatus, ChatStreamAccumulator, ChatStreamFinish, FinishReason,
    ReasoningPartKind, StreamChunk, StructuredStreamEvent as Event,
};
use querymt::error::LLMError;
use querymt::{FunctionCall, ToolCall, Usage};
use serde_json::Value;

use crate::error::{format_error, native_finish_failure};

#[derive(Debug, Default)]
struct CallState {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
    started: bool,
}

/// The host waits for a first item before handing the stream to the caller.
/// ResponseMetadata releases that wait without committing output, but also
/// selects structured accumulation: flat deltas alone would then be ignored.
#[derive(Debug, Default)]
struct PrefillStream {
    reply: ChatStreamAccumulator,
    last_reasoning: Option<bool>,
    index: usize,
}

impl PrefillStream {
    fn project(&mut self, chunks: Vec<StreamChunk>) -> Result<Vec<StreamChunk>, LLMError> {
        let mut out = Vec::new();
        for chunk in chunks {
            self.reply
                .push(&chunk)
                .map_err(|e| format_error(e.to_string(), ""))?;
            match chunk {
                StreamChunk::Text(_) | StreamChunk::Thinking(_) => {
                    let reasoning = matches!(chunk, StreamChunk::Thinking(_));
                    if self.last_reasoning != Some(reasoning) {
                        if self.last_reasoning.replace(reasoning).is_some() {
                            self.index += 1;
                        }
                        // Use the same item shape as the flat accumulator, before
                        // the first real delta. No empty item is emitted on a ping.
                        let mut start = ChatStreamAccumulator::new();
                        let empty = if reasoning {
                            StreamChunk::Thinking(String::new())
                        } else {
                            StreamChunk::Text(String::new())
                        };
                        start
                            .push(&empty)
                            .map_err(|e| format_error(e.to_string(), ""))?;
                        for item in start.output().items {
                            out.push(StreamChunk::Structured(Event::ItemStarted {
                                output_index: self.index,
                                item,
                            }));
                        }
                    }
                    let event = match chunk {
                        StreamChunk::Text(delta) => Event::MessagePartDelta {
                            output_index: self.index,
                            content_index: 0,
                            delta: ChatMessagePartDelta::Text { delta },
                        },
                        StreamChunk::Thinking(delta) => Event::ReasoningPartDelta {
                            output_index: self.index,
                            part: ReasoningPartKind::Content,
                            part_index: 0,
                            delta,
                        },
                        _ => unreachable!(),
                    };
                    out.push(StreamChunk::Structured(event));
                }
                StreamChunk::Done { finish_reason } => {
                    let (status, output) = match std::mem::take(&mut self.reply).finish() {
                        ChatStreamFinish::Completed(output) => {
                            (ChatOutputStatus::Completed, output)
                        }
                        ChatStreamFinish::Incomplete { output, .. } => {
                            (ChatOutputStatus::Incomplete, output)
                        }
                        ChatStreamFinish::Failed { error, .. } => {
                            return Err(format_error(error.to_string(), ""));
                        }
                    };
                    for (output_index, item) in output.items.into_iter().enumerate() {
                        out.push(StreamChunk::Structured(Event::ItemCompleted {
                            output_index,
                            item,
                        }));
                    }
                    out.push(StreamChunk::Structured(Event::ResponseTerminal {
                        status,
                        usage: output.usage,
                        finish_reason: Some(finish_reason),
                        detail: None,
                    }));
                }
                StreamChunk::Usage(_) => {} // Carried once, on ResponseTerminal.
                // Preserve incremental tool events. Only complete calls become items.
                other => out.push(other),
            }
        }
        Ok(out)
    }
}

/// Decoder of one reply.
#[derive(Debug)]
pub(crate) struct Decoder {
    offered: HashSet<String>,
    calls: BTreeMap<usize, CallState>,
    finish: Option<String>,
    usage: Option<Usage>,
    closed: bool,
    started: bool,
    prefill: Option<Box<PrefillStream>>,
}

impl Decoder {
    /// A decoder for a request that offered the tools named in `offered`.
    pub(crate) fn new(offered: HashSet<String>) -> Self {
        Self {
            offered,
            calls: BTreeMap::new(),
            finish: None,
            usage: None,
            closed: false,
            started: false,
            prefill: None,
        }
    }

    /// Whether the reply has been closed (by the terminal event or by [`Self::close`]).
    pub(crate) const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Decode one native event. An error ends the reply.
    pub(crate) fn push(
        &mut self,
        delta: &str,
        finished: bool,
    ) -> Result<Vec<StreamChunk>, LLMError> {
        if self.closed {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        if delta.starts_with(':') {
            if !self.started && !finished {
                self.started = true;
                self.prefill = Some(Box::default());
                out.push(StreamChunk::Structured(Event::ResponseMetadata {
                    response_id: None,
                    status: Some(ChatOutputStatus::InProgress),
                    usage: None,
                    finish_reason: None,
                    provenance: None,
                }));
            }
        } else if !delta.is_empty() {
            self.decode_chunk(delta, &mut out)?;
            self.started |= !out.is_empty();
            if let Some(stream) = &mut self.prefill {
                out = stream.project(out)?;
            }
        }
        if finished {
            out.extend(self.close()?);
        }
        Ok(out)
    }

    fn decode_chunk(&mut self, delta: &str, out: &mut Vec<StreamChunk>) -> Result<(), LLMError> {
        let chunk: Value = serde_json::from_str(delta).map_err(|err| {
            format_error(format!("native stream event is not JSON: {err}"), delta)
        })?;
        let Some(object) = chunk.as_object() else {
            return Err(format_error(
                "native stream event is not a JSON object",
                delta,
            ));
        };
        if let Some(error) = object.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .map_or_else(|| error.to_string(), str::to_owned);
            return Err(crate::error::request_error(&vllm_cpp::Error::Runtime {
                message,
            }));
        }
        if let Some(usage) = object.get("usage").filter(|usage| !usage.is_null()) {
            self.usage = Some(parse_usage(usage, delta)?);
        }
        let choices = match object.get("choices") {
            Some(Value::Array(choices)) => choices,
            Some(Value::Null) | None if self.usage.is_some() => return Ok(()),
            _ => return Err(format_error("native stream event has no `choices`", delta)),
        };
        let Some(choice) = choices.first() else {
            if object.get("usage").is_some_and(|usage| !usage.is_null()) {
                return Ok(());
            }
            return Err(format_error(
                "native stream event has neither choices nor usage",
                delta,
            ));
        };
        // Deltas after the finish reason are ignored.
        if self.finish.is_some() {
            return Ok(());
        }
        if let Some(message) = choice.get("delta").filter(|d| !d.is_null()) {
            for key in ["reasoning", "reasoning_content"] {
                if let Some(text) = message.get(key).and_then(Value::as_str)
                    && !text.is_empty()
                {
                    out.push(StreamChunk::Thinking(text.to_owned()));
                }
            }
            if let Some(text) = message.get("content").and_then(Value::as_str)
                && !text.is_empty()
            {
                out.push(StreamChunk::Text(text.to_owned()));
            }
            if let Some(calls) = message.get("tool_calls").filter(|c| !c.is_null()) {
                let Some(calls) = calls.as_array() else {
                    return Err(format_error("`tool_calls` is not an array", delta));
                };
                for call in calls {
                    self.decode_call(call, delta, out)?;
                }
            }
        }
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish = Some(reason.to_owned());
        }
        Ok(())
    }

    fn decode_call(
        &mut self,
        call: &Value,
        raw: &str,
        out: &mut Vec<StreamChunk>,
    ) -> Result<(), LLMError> {
        let index = call
            .get("index")
            .and_then(Value::as_u64)
            .and_then(|index| usize::try_from(index).ok())
            .ok_or_else(|| format_error("tool call delta without an index", raw))?;
        let state = self.calls.entry(index).or_default();
        if let Some(id) = call
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            match &state.id {
                Some(known) if known != id && !state.started => state.id = Some(id.to_owned()),
                Some(known) if known != id => {
                    return Err(format_error(
                        format!("tool call {index} changed its id from `{known}` to `{id}`"),
                        raw,
                    ));
                }
                Some(_) => {}
                None if state.started => {}
                None => state.id = Some(id.to_owned()),
            }
        }
        let function = call.get("function");
        if let Some(name) = function
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        {
            match &state.name {
                Some(known) if known != name => {
                    return Err(format_error(
                        format!("tool call {index} changed its name from `{known}` to `{name}`"),
                        raw,
                    ));
                }
                Some(_) => {}
                None => {
                    if !self.offered.contains(name) {
                        return Err(LLMError::ResponseFormatError {
                            message: format!(
                                "vllm_cpp: the model called the tool `{name}`, which the request did not offer"
                            ),
                            raw_response: String::new(),
                        });
                    }
                    state.name = Some(name.to_owned());
                }
            }
        }
        let fragment = function
            .and_then(|f| f.get("arguments"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if state.started {
            if !fragment.is_empty() {
                state.arguments.push_str(fragment);
                out.push(StreamChunk::ToolUseInputDelta {
                    index,
                    partial_json: fragment.to_owned(),
                });
            }
            return Ok(());
        }
        state.arguments.push_str(fragment);
        if let Some(name) = state.name.clone() {
            let id = state
                .id
                .get_or_insert_with(|| format!("call_{index}"))
                .clone();
            state.started = true;
            out.push(StreamChunk::ToolUseStart { index, id, name });
            if !state.arguments.is_empty() {
                out.push(StreamChunk::ToolUseInputDelta {
                    index,
                    partial_json: state.arguments.clone(),
                });
            }
        }
        Ok(())
    }

    /// Close the reply: usage if seen, the calls whose arguments are complete,
    /// and `Done` with the finish reason of design D15.
    pub(crate) fn close(&mut self) -> Result<Vec<StreamChunk>, LLMError> {
        if self.closed {
            return Ok(Vec::new());
        }
        self.closed = true;
        let Some(reason) = self.finish.take() else {
            return Err(format_error(
                "the native stream ended without a finish reason",
                String::new(),
            ));
        };
        let native = match reason.as_str() {
            "stop" => FinishReason::Stop,
            "length" => FinishReason::Length,
            "tool_calls" => FinishReason::ToolCalls,
            "repetition" => FinishReason::Other,
            "abort" | "error" => return Err(native_finish_failure(&reason)),
            other => {
                log::warn!(
                    "native finish reason `{other}` is not known to the provider; reported as unknown"
                );
                FinishReason::Unknown
            }
        };
        let mut out = Vec::new();
        match self.usage.take() {
            Some(usage) => out.push(StreamChunk::Usage(usage)),
            None => log::warn!("the native engine reported no usage for this reply"),
        }
        let mut all_complete = true;
        for (index, call) in std::mem::take(&mut self.calls) {
            let (Some(id), Some(name), true) = (call.id, call.name, call.started) else {
                // A call whose name never arrived was cut before it was usable.
                all_complete = false;
                continue;
            };
            if is_complete_object(&call.arguments) {
                out.push(StreamChunk::ToolUseComplete {
                    index,
                    tool_call: ToolCall {
                        id,
                        call_type: "function".to_owned(),
                        function: FunctionCall {
                            name,
                            arguments: call.arguments,
                        },
                    },
                    extensions: querymt::chat::Extensions::default(),
                });
            } else {
                all_complete = false;
            }
        }
        let finish_reason = if native == FinishReason::ToolCalls && !all_complete {
            FinishReason::Length
        } else {
            native
        };
        out.push(StreamChunk::Done { finish_reason });
        match &mut self.prefill {
            Some(stream) => stream.project(out),
            None => Ok(out),
        }
    }
}

/// Whether tool arguments are one complete JSON object. An object is
/// self-delimiting: if it parses, the model closed it.
fn is_complete_object(arguments: &str) -> bool {
    serde_json::from_str::<Value>(arguments).is_ok_and(|value| value.is_object())
}

fn parse_usage(usage: &Value, raw: &str) -> Result<Usage, LLMError> {
    let count = |key: &str| -> Result<u32, LLMError> {
        match usage.get(key) {
            None | Some(Value::Null) => Ok(0),
            Some(value) => value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| format_error(format!("usage `{key}` is not a count"), raw)),
        }
    };
    Ok(Usage {
        input_tokens: count("prompt_tokens")?,
        output_tokens: count("completion_tokens")?,
        ..Usage::default()
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// Native events in their real shape (design D22).
    pub(crate) mod native {
        use serde_json::json;

        pub(crate) fn content(text: &str) -> String {
            json!({"object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]}).to_string()
        }
        pub(crate) fn reasoning(text: &str) -> String {
            json!({"object":"chat.completion.chunk","choices":[{"index":0,"delta":{"reasoning":text},"finish_reason":null}]}).to_string()
        }
        pub(crate) fn call_start(index: usize, id: &str, name: &str, arguments: &str) -> String {
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":index,"id":id,"type":"function","function":{"name":name,"arguments":arguments}}]},"finish_reason":null}]}).to_string()
        }
        pub(crate) fn call_arguments(index: usize, arguments: &str) -> String {
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":index,"function":{"arguments":arguments}}]},"finish_reason":null}]}).to_string()
        }
        pub(crate) fn finish(reason: &str) -> String {
            json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]}).to_string()
        }
        pub(crate) fn usage(prompt: u32, completion: u32) -> String {
            json!({"choices":[],"usage":{"prompt_tokens":prompt,"completion_tokens":completion,"total_tokens":prompt+completion}}).to_string()
        }
    }

    pub(crate) fn render(chunk: &StreamChunk) -> Value {
        serde_json::to_value(chunk).expect("chunk serializes")
    }

    fn decoder(tools: &[&str]) -> Decoder {
        Decoder::new(tools.iter().map(|t| (*t).to_owned()).collect())
    }

    /// Feed events (`None` = the terminal empty event) and collect the outcome.
    fn run(decoder: &mut Decoder, events: &[Option<String>]) -> (Vec<Value>, Option<LLMError>) {
        let mut out = Vec::new();
        for event in events {
            let result = match event {
                Some(delta) => decoder.push(delta, false),
                None => decoder.push("", true),
            };
            match result {
                Ok(chunks) => out.extend(chunks.iter().map(render)),
                Err(err) => return (out, Some(err)),
            }
        }
        (out, None)
    }

    fn done(reason: &str) -> Value {
        json!({"done":{"finish_reason":reason}})
    }

    fn usage(input: u32, output: u32) -> Value {
        render(&StreamChunk::Usage(Usage {
            input_tokens: input,
            output_tokens: output,
            ..Usage::default()
        }))
    }

    fn complete(index: usize, id: &str, name: &str, arguments: &str) -> Value {
        json!({"tool_use_complete":{"index":index,"tool_call":{"id":id,"type":"function","function":{"name":name,"arguments":arguments}}}})
    }

    fn start(index: usize, id: &str, name: &str) -> Value {
        json!({"tool_use_start":{"index":index,"id":id,"name":name}})
    }

    fn input(index: usize, partial: &str) -> Value {
        json!({"tool_use_input_delta":{"index":index,"partial_json":partial}})
    }

    #[test]
    fn text_and_reasoning_are_streamed_apart() {
        let (out, err) = run(
            &mut decoder(&[]),
            &[
                Some(native::reasoning("think")),
                Some(native::content("hi")),
                Some(native::finish("stop")),
                Some(native::usage(1, 2)),
                None,
            ],
        );
        assert!(err.is_none());
        assert_eq!(
            out,
            vec![
                json!({"thinking":"think"}),
                json!({"text":"hi"}),
                usage(1, 2),
                done("Stop")
            ]
        );
    }

    #[test]
    fn terminal_empty_event_ends_the_reply() {
        let mut decoder = decoder(&[]);
        let (out, err) = run(
            &mut decoder,
            &[
                Some(native::content("hi")),
                Some(native::finish("stop")),
                None,
            ],
        );
        assert!(err.is_none());
        assert_eq!(out, vec![json!({"text":"hi"}), done("Stop")]);
        assert!(decoder.is_closed());
    }

    #[test]
    fn prefill_opens_once_without_committing_output() {
        let mut decoder = decoder(&["lookup"]);
        let first = decoder.push(":", false).unwrap();
        assert!(matches!(
            first.as_slice(),
            [StreamChunk::Structured(Event::ResponseMetadata {
                usage: None,
                finish_reason: None,
                ..
            })]
        ));
        assert!(decoder.push(":", false).unwrap().is_empty());
        let mut reply = ChatStreamAccumulator::new();
        reply.push(&first[0]).unwrap();
        assert!(reply.output().items.is_empty());
        for event in [
            native::reasoning("why"),
            native::content("hi"),
            native::content("!"),
            native::call_start(0, "c1", "lookup", "{}"),
            native::finish("tool_calls"),
            native::usage(12, 3),
        ] {
            for chunk in decoder.push(&event, false).unwrap() {
                reply.push(&chunk).unwrap();
            }
        }
        for chunk in decoder.close().unwrap() {
            reply.push(&chunk).unwrap();
        }
        let ChatStreamFinish::Completed(output) = reply.finish() else {
            panic!("expected a completed reply")
        };
        assert_eq!(output.items.len(), 3);
        assert_eq!(output.text().as_deref(), Some("hi!"));
        assert_eq!(output.function_calls().count(), 1);
        assert_eq!(output.finish_reason, Some(FinishReason::ToolCalls));
        assert_eq!(output.usage.unwrap().input_tokens, 12);
    }

    #[test]
    fn interrupted_tool_after_prefill_does_not_create_a_message_or_call() {
        let mut decoder = decoder(&["lookup"]);
        let mut reply = ChatStreamAccumulator::new();
        for event in [
            ":".to_owned(),
            native::call_start(0, "c1", "lookup", "{\"x\":"),
            native::finish("tool_calls"),
        ] {
            for chunk in decoder.push(&event, false).unwrap() {
                reply.push(&chunk).unwrap();
            }
        }
        for chunk in decoder.close().unwrap() {
            reply.push(&chunk).unwrap();
        }
        let ChatStreamFinish::Incomplete { output, .. } = reply.finish() else {
            panic!("expected a truncated reply")
        };
        assert!(output.items.is_empty());
        assert!(output.usage.is_none());
        assert_eq!(output.finish_reason, Some(FinishReason::Length));
    }

    #[test]
    fn keep_alive_frame_is_ignored() {
        let (out, err) = run(
            &mut decoder(&[]),
            &[
                Some(native::content("hi")),
                Some(":".to_owned()),
                Some(":".to_owned()),
                Some(native::finish("stop")),
                Some(native::usage(4, 1)),
                None,
            ],
        );
        assert!(err.is_none());
        assert_eq!(out, vec![json!({"text":"hi"}), usage(4, 1), done("Stop")]);
    }

    #[test]
    fn usage_after_the_finish_chunk_is_reported() {
        let (out, err) = run(
            &mut decoder(&[]),
            &[
                Some(native::finish("stop")),
                Some(native::usage(12, 3)),
                None,
            ],
        );
        assert!(err.is_none());
        assert_eq!(out, vec![usage(12, 3), done("Stop")]);
    }

    #[test]
    fn stream_that_ends_without_a_finish_reason_is_an_error() {
        let (out, err) = run(&mut decoder(&[]), &[Some(native::content("hi")), None]);
        assert_eq!(out, vec![json!({"text":"hi"})]);
        assert!(
            matches!(err, Some(LLMError::ResponseFormatError { .. })),
            "{err:?}"
        );
    }

    #[test]
    fn usage_maps_prompt_and_completion_tokens() {
        let (out, _) = run(
            &mut decoder(&[]),
            &[
                Some(native::finish("stop")),
                Some(native::usage(127, 9)),
                None,
            ],
        );
        assert_eq!(
            out[0],
            json!({"usage":{"input_tokens":127,"output_tokens":9,"reasoning_tokens":0,"cache_read":0,"cache_write":0}})
        );
    }

    #[test]
    fn undecodable_native_output_is_a_response_format_error() {
        let (out, err) = run(
            &mut decoder(&[]),
            &[
                Some(native::content("hi")),
                Some("data: garbage".to_owned()),
            ],
        );
        assert_eq!(out, vec![json!({"text":"hi"})]);
        match err {
            Some(LLMError::ResponseFormatError { raw_response, .. }) => {
                assert_eq!(raw_response, "data: garbage");
            }
            other => panic!("expected a response format error, got {other:?}"),
        }
    }

    #[test]
    fn usage_precedes_the_single_done() {
        let mut decoder = decoder(&[]);
        let (out, err) = run(
            &mut decoder,
            &[
                Some(native::finish("stop")),
                Some(native::usage(12, 3)),
                None,
            ],
        );
        assert!(err.is_none());
        assert_eq!(out, vec![usage(12, 3), done("Stop")]);
        // Nothing follows the done event.
        assert!(
            decoder
                .push(&native::content("late"), false)
                .unwrap()
                .is_empty()
        );
        assert!(decoder.close().unwrap().is_empty());
    }

    #[test]
    fn missing_usage_still_completes() {
        let (out, err) = run(&mut decoder(&[]), &[Some(native::finish("stop")), None]);
        assert!(err.is_none());
        assert_eq!(out, vec![done("Stop")]);
    }

    #[test]
    fn repetition_finish_is_reported_as_other() {
        let (out, _) = run(
            &mut decoder(&[]),
            &[Some(native::finish("repetition")), None],
        );
        assert_eq!(out, vec![done("Other")]);
    }

    #[test]
    fn unknown_finish_value_is_reported_as_unknown() {
        crate::tests::capture_logs();
        let (out, err) = run(&mut decoder(&[]), &[Some(native::finish("paused")), None]);
        assert!(err.is_none());
        assert_eq!(out, vec![done("Unknown")]);
        assert!(crate::tests::logged("WARN", "`paused`"));
    }

    #[test]
    fn native_abort_finish_is_an_error() {
        for reason in ["abort", "error"] {
            let (out, err) = run(&mut decoder(&[]), &[Some(native::finish(reason)), None]);
            assert!(out.is_empty());
            assert!(err.is_some_and(|e| e.to_string().contains(reason)));
        }
    }

    #[test]
    fn tool_call_is_streamed_and_completed() {
        let (out, err) = run(
            &mut decoder(&["lookup"]),
            &[
                Some(native::call_start(0, "c1", "lookup", "{\"x\":")),
                Some(native::call_arguments(0, "1}")),
                Some(native::finish("tool_calls")),
                Some(native::usage(12, 3)),
                None,
            ],
        );
        assert!(err.is_none());
        assert_eq!(
            out,
            vec![
                start(0, "c1", "lookup"),
                input(0, "{\"x\":"),
                input(0, "1}"),
                usage(12, 3),
                complete(0, "c1", "lookup", "{\"x\":1}"),
                done("ToolCalls"),
            ]
        );
    }

    #[test]
    fn call_to_a_tool_that_was_not_offered_is_an_error() {
        let (out, err) = run(
            &mut decoder(&["lookup"]),
            &[
                Some(native::call_start(0, "c1", "delete_all", "{}")),
                Some(native::finish("tool_calls")),
                None,
            ],
        );
        assert!(out.is_empty());
        assert!(err.is_some_and(|e| e.to_string().contains("delete_all")));
    }

    #[test]
    fn reply_cut_inside_tool_arguments_finishes_as_length() {
        let (out, err) = run(
            &mut decoder(&["write"]),
            &[
                Some(native::call_start(0, "c1", "write", "{\"path\":\"/tmp/a")),
                Some(native::finish("tool_calls")),
                Some(native::usage(10, 24)),
                None,
            ],
        );
        assert!(err.is_none());
        assert_eq!(
            out,
            vec![
                start(0, "c1", "write"),
                input(0, "{\"path\":\"/tmp/a"),
                usage(10, 24),
                done("Length"),
            ]
        );
    }

    #[test]
    fn call_completed_before_the_cut_is_kept() {
        let (out, err) = run(
            &mut decoder(&["a", "b"]),
            &[
                Some(native::call_start(0, "c1", "a", "{\"x\":1}")),
                Some(native::call_start(1, "c2", "b", "{\"y\":")),
                Some(native::finish("tool_calls")),
                Some(native::usage(10, 24)),
                None,
            ],
        );
        assert!(err.is_none());
        assert_eq!(
            out,
            vec![
                start(0, "c1", "a"),
                input(0, "{\"x\":1}"),
                start(1, "c2", "b"),
                input(1, "{\"y\":"),
                usage(10, 24),
                complete(0, "c1", "a", "{\"x\":1}"),
                done("Length"),
            ]
        );
    }

    #[test]
    fn complete_tool_reply_at_the_output_cap_finishes_as_tool_calls() {
        let (out, err) = run(
            &mut decoder(&["lookup"]),
            &[
                Some(native::call_start(0, "c1", "lookup", "{\"x\":1}")),
                Some(native::finish("tool_calls")),
                Some(native::usage(10, 64)),
                None,
            ],
        );
        assert!(err.is_none());
        assert_eq!(
            out,
            vec![
                start(0, "c1", "lookup"),
                input(0, "{\"x\":1}"),
                usage(10, 64),
                complete(0, "c1", "lookup", "{\"x\":1}"),
                done("ToolCalls"),
            ]
        );
    }

    #[test]
    fn incomplete_arguments_without_usage_finish_as_length() {
        let (out, err) = run(
            &mut decoder(&["lookup"]),
            &[
                Some(native::call_start(0, "c1", "lookup", "{\"x\":")),
                Some(native::finish("tool_calls")),
                None,
            ],
        );
        assert!(err.is_none());
        assert_eq!(
            out,
            vec![
                start(0, "c1", "lookup"),
                input(0, "{\"x\":"),
                done("Length")
            ]
        );
    }
}
