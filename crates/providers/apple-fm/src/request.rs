//! `ChatCall` + config -> shim request JSON (design D4). All validation happens here, so
//! the Swift side receives a flat, already-checked turn list.

use std::collections::HashMap;

use querymt::chat::{
    ChatCall, ChatInputPart, ChatMessage, ChatMessagePart, ChatOutput, ChatOutputItem, ChatRole,
    ToolResultPart,
};
use querymt::error::LLMError;
use serde::Serialize;
use serde_json::Value;

use crate::config::{AppleFmConfig, Sampling, ValidConfig};
use crate::schema::{self, SchemaIr};

pub(crate) const TEXT_ONLY: &str = "apple_fm accepts text only";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ShimRequest {
    pub model: String,
    pub adapter_path: Option<String>,
    pub instructions: Option<String>,
    pub turns: Vec<Turn>,
    pub prompt: String,
    pub tools: Vec<ToolSpec>,
    pub output_schema: Option<SchemaIr>,
    pub options: Options,
    pub stream: bool,
    pub wait_timeout_secs: Option<u64>,
    pub spotlight: Option<SpotlightSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Turn {
    User {
        text: String,
    },
    Assistant {
        text: String,
    },
    ToolCalls {
        calls: Vec<Call>,
    },
    ToolResult {
        id: String,
        name: String,
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Call {
    pub id: String,
    pub name: String,
    /// A JSON object, as a string.
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub schema: SchemaIr,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Options {
    pub temperature: Option<f64>,
    pub sampling: Option<SamplingSpec>,
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SamplingSpec {
    /// `greedy`, `top_k` or `top_p`.
    pub mode: &'static str,
    pub k: Option<u32>,
    pub p: Option<f64>,
    pub seed: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SpotlightSpec {
    pub scopes: Vec<String>,
    pub limit: u32,
}

impl ShimRequest {
    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("shim request serializes")
    }
}

fn invalid(msg: impl Into<String>) -> LLMError {
    LLMError::InvalidRequest(msg.into())
}

fn sampling_spec(sampling: Sampling) -> SamplingSpec {
    match sampling {
        Sampling::Greedy => SamplingSpec {
            mode: "greedy",
            k: None,
            p: None,
            seed: None,
        },
        Sampling::TopK { k, seed } => SamplingSpec {
            mode: "top_k",
            k: Some(k),
            p: None,
            seed,
        },
        Sampling::TopP { p, seed } => SamplingSpec {
            mode: "top_p",
            k: None,
            p: Some(p),
            seed,
        },
    }
}

/// Makes sure tool-call arguments are a JSON object string.
fn normalize_arguments(arguments: &str) -> String {
    match serde_json::from_str::<Value>(arguments) {
        Ok(v @ Value::Object(_)) => v.to_string(),
        _ => "{}".to_owned(),
    }
}

/// Text of an assistant output; reasoning and opaque items are omitted.
fn assistant_parts(output: &ChatOutput) -> Result<(String, Vec<Call>), LLMError> {
    let mut text = String::new();
    let mut calls = Vec::new();
    for item in &output.items {
        match item {
            ChatOutputItem::Message(message) => {
                for part in &message.parts {
                    match part {
                        ChatMessagePart::Text { text: t, .. }
                        | ChatMessagePart::Refusal { refusal: t, .. } => text.push_str(t),
                        ChatMessagePart::Media(media) => {
                            return Err(invalid(format!(
                                "{TEXT_ONLY}; got {:?} media in an assistant message",
                                media.kind
                            )));
                        }
                        ChatMessagePart::Opaque(_) => {}
                    }
                }
            }
            ChatOutputItem::FunctionCall(call) => calls.push(Call {
                id: call.call_id.clone(),
                name: call.name.clone(),
                arguments: normalize_arguments(&call.arguments),
            }),
            // Reasoning from any provider is not replayed.
            ChatOutputItem::Reasoning(_) | ChatOutputItem::Opaque(_) => {}
        }
    }
    Ok((text, calls))
}

fn tool_result_text(result: &querymt::chat::ToolResult) -> Result<String, LLMError> {
    let mut text = String::new();
    for part in &result.parts {
        match part {
            ToolResultPart::Text { text: t } => text.push_str(t),
            ToolResultPart::Attachment(media) => {
                return Err(invalid(format!(
                    "{TEXT_ONLY}; tool result {} holds {:?} media",
                    result.call_id, media.kind
                )));
            }
        }
    }
    Ok(text)
}

struct Replay {
    turns: Vec<Turn>,
    /// call id -> tool name, for matching tool results.
    names: HashMap<String, String>,
}

impl Replay {
    /// Adds one message. Returns its user text, which the caller turns into a `user`
    /// turn (or, for the last message, into the prompt).
    fn message(&mut self, message: &ChatMessage) -> Result<Option<String>, LLMError> {
        match message.role {
            ChatRole::Assistant => {
                if let Some(output) = message.output() {
                    let (text, calls) = assistant_parts(output)?;
                    if !text.is_empty() {
                        self.turns.push(Turn::Assistant { text });
                    }
                    if !calls.is_empty() {
                        for call in &calls {
                            self.names.insert(call.id.clone(), call.name.clone());
                        }
                        self.turns.push(Turn::ToolCalls { calls });
                    }
                } else if let Some(parts) = message.input() {
                    let text: String = parts.iter().filter_map(ChatInputPart::as_text).collect();
                    if !text.is_empty() {
                        self.turns.push(Turn::Assistant { text });
                    }
                }
                Ok(None)
            }
            ChatRole::User => {
                let mut text = String::new();
                for part in message.input().unwrap_or_default() {
                    match part {
                        ChatInputPart::Text { text: t } => {
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            text.push_str(t);
                        }
                        ChatInputPart::Attachment(media) => {
                            return Err(invalid(format!(
                                "{TEXT_ONLY}; got a {:?} attachment",
                                media.kind
                            )));
                        }
                        ChatInputPart::ToolChange(_) => {}
                        ChatInputPart::ToolResult(result) => {
                            let name = self.names.get(&result.call_id).ok_or_else(|| {
                                invalid(format!(
                                    "tool result for call id {} matches no earlier function call",
                                    result.call_id
                                ))
                            })?;
                            self.turns.push(Turn::ToolResult {
                                id: result.call_id.clone(),
                                name: name.clone(),
                                text: tool_result_text(result)?,
                            });
                        }
                    }
                }
                Ok(Some(text).filter(|t| !t.is_empty()))
            }
        }
    }
}

/// Builds the shim request for one `chat` or `chat_stream` call.
pub fn build(
    cfg: &AppleFmConfig,
    valid: &ValidConfig,
    output_schema: Option<&SchemaIr>,
    call: &ChatCall<'_>,
    stream: bool,
) -> Result<ShimRequest, LLMError> {
    let Some((last, earlier)) = call.messages.split_last() else {
        return Err(invalid(
            "the conversation is empty; it must end with a user or tool-result message",
        ));
    };
    if last.role != ChatRole::User {
        return Err(invalid(
            "the conversation must end with a user or tool-result message",
        ));
    }

    let mut replay = Replay {
        turns: Vec::new(),
        names: HashMap::new(),
    };
    for message in earlier {
        if let Some(text) = replay.message(message)? {
            replay.turns.push(Turn::User { text });
        }
    }
    let prompt = replay.message(last)?;
    let has_trailing_result = matches!(replay.turns.last(), Some(Turn::ToolResult { .. }));
    if prompt.is_none() && !has_trailing_result {
        return Err(invalid("the last message holds no text and no tool result"));
    }

    let mut tools = Vec::new();
    for tool in call.tools.unwrap_or_default() {
        let function = &tool.function;
        let schema = schema::convert_tool(&function.name, &function.parameters).map_err(invalid)?;
        tools.push(ToolSpec {
            name: function.name.clone(),
            description: function.description.clone(),
            schema,
        });
    }

    let instructions = {
        let joined = cfg.system.join("\n\n");
        Some(joined).filter(|s| !s.is_empty())
    };

    Ok(ShimRequest {
        model: valid.model.clone(),
        adapter_path: valid
            .adapter_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        instructions,
        turns: replay.turns,
        prompt: prompt.unwrap_or_default(),
        tools,
        output_schema: output_schema.cloned(),
        options: Options {
            temperature: valid.temperature,
            sampling: valid.sampling.map(sampling_spec),
            max_tokens: call.options.max_tokens.or(valid.max_tokens),
        },
        stream,
        wait_timeout_secs: valid.wait_until_ready.then_some(valid.wait_timeout_secs),
        spotlight: valid.spotlight.as_ref().map(|s| SpotlightSpec {
            scopes: s
                .scopes
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            limit: s.limit,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt::chat::{
        ChatMessage, FunctionTool, GenerationOptions, MediaKind, MediaPart, MediaSource,
        ReasoningEffort, Tool, ToolResult,
    };
    use serde_json::json;

    fn cfg(value: Value) -> (AppleFmConfig, ValidConfig) {
        let cfg: AppleFmConfig = serde_json::from_value(value).unwrap();
        let valid = cfg.validate().unwrap();
        (cfg, valid)
    }

    fn run(
        value: Value,
        messages: &[ChatMessage],
        tools: Option<&[Tool]>,
        opts: GenerationOptions,
    ) -> Result<ShimRequest, LLMError> {
        let (cfg, valid) = cfg(value);
        let call = ChatCall::new(messages).maybe_tools(tools).options(opts);
        build(&cfg, &valid, None, &call, false)
    }

    fn user(text: &str) -> ChatMessage {
        ChatMessage::user().text(text).build()
    }

    fn assistant(text: &str) -> ChatMessage {
        ChatMessage::assistant().text(text).build()
    }

    fn weather_tool() -> Tool {
        Tool {
            tool_type: "function".into(),
            function: FunctionTool {
                name: "get_weather".into(),
                description: "Weather".into(),
                parameters: json!({"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}),
                strict: None,
            },
        }
    }

    #[allow(clippy::needless_pass_by_value)]
    fn msg_text(e: LLMError) -> String {
        e.to_string()
    }

    #[test]
    fn earlier_turns_are_replayed_and_last_user_is_the_prompt() {
        let msgs = [
            user("My name is Ada."),
            assistant("Hello Ada."),
            user("What is my name?"),
        ];
        let req = run(json!({}), &msgs, None, GenerationOptions::NONE).unwrap();
        assert_eq!(
            req.turns,
            vec![
                Turn::User {
                    text: "My name is Ada.".into()
                },
                Turn::Assistant {
                    text: "Hello Ada.".into()
                },
            ]
        );
        assert_eq!(req.prompt, "What is my name?");
    }

    #[test]
    fn system_messages_become_instructions() {
        let req = run(
            json!({"system": ["Answer in French.", "Be brief."]}),
            &[user("Say hello.")],
            None,
            GenerationOptions::NONE,
        )
        .unwrap();
        assert_eq!(
            req.instructions.as_deref(),
            Some("Answer in French.\n\nBe brief.")
        );
        assert_eq!(req.prompt, "Say hello.");
        let none = run(json!({}), &[user("x")], None, GenerationOptions::NONE).unwrap();
        assert_eq!(none.instructions, None);
    }

    #[test]
    fn image_input_rejected() {
        let media = MediaPart::new(
            MediaKind::Image,
            Some("image/png".parse().unwrap()),
            MediaSource::Inline {
                data: vec![1, 2, 3],
            },
        );
        let msg = ChatMessage::user()
            .text("look")
            .attachment(media.unwrap())
            .build();
        let e = run(json!({}), &[msg], None, GenerationOptions::NONE).unwrap_err();
        assert!(matches!(e, LLMError::InvalidRequest(_)));
        assert!(msg_text(e).contains("text only"));
    }

    #[test]
    fn history_ending_with_an_assistant_turn_rejected() {
        let e = run(
            json!({}),
            &[user("hi"), assistant("hello")],
            None,
            GenerationOptions::NONE,
        )
        .unwrap_err();
        assert!(matches!(e, LLMError::InvalidRequest(_)));
        assert!(msg_text(e).contains("must end with a user or tool-result message"));
    }

    #[test]
    fn empty_history_rejected() {
        let e = run(json!({}), &[], None, GenerationOptions::NONE).unwrap_err();
        assert!(matches!(e, LLMError::InvalidRequest(_)));
    }

    #[test]
    fn orphan_tool_result_rejected() {
        let msg = ChatMessage::user()
            .tool_result_value(ToolResult::text("call_x", "12°C"))
            .build();
        let e = run(json!({}), &[user("hi"), msg], None, GenerationOptions::NONE).unwrap_err();
        assert!(matches!(e, LLMError::InvalidRequest(_)));
        assert!(msg_text(e).contains("call_x"));
    }

    #[test]
    fn reasoning_from_another_provider_ignored() {
        let msgs = [
            user("hi"),
            ChatMessage::assistant()
                .thinking("secret chain of thought")
                .text("hello")
                .build(),
            user("again"),
        ];
        let req = run(json!({}), &msgs, None, GenerationOptions::NONE).unwrap();
        let json = serde_json::to_string(&req).unwrap();
        assert!(!json.contains("secret chain of thought"));
        assert!(req.turns.contains(&Turn::Assistant {
            text: "hello".into()
        }));
    }

    #[test]
    fn tool_result_replayed_with_call_name() {
        let msgs = [
            user("Weather in Oslo?"),
            ChatMessage::assistant()
                .tool_use("call_1", "get_weather", json!({"city": "Oslo"}))
                .build(),
            ChatMessage::user()
                .tool_result_value(ToolResult::text("call_1", "12°C, cloudy"))
                .build(),
        ];
        let tools = [weather_tool()];
        let req = run(json!({}), &msgs, Some(&tools), GenerationOptions::NONE).unwrap();
        assert_eq!(
            req.turns,
            vec![
                Turn::User {
                    text: "Weather in Oslo?".into()
                },
                Turn::ToolCalls {
                    calls: vec![Call {
                        id: "call_1".into(),
                        name: "get_weather".into(),
                        arguments: r#"{"city":"Oslo"}"#.into(),
                    }]
                },
                Turn::ToolResult {
                    id: "call_1".into(),
                    name: "get_weather".into(),
                    text: "12°C, cloudy".into()
                },
            ]
        );
        assert_eq!(req.prompt, "");
        assert_eq!(req.tools.len(), 1);
    }

    #[test]
    fn no_tools_offered_when_tools_are_disabled() {
        let req = run(json!({}), &[user("hi")], None, GenerationOptions::NONE).unwrap();
        assert!(req.tools.is_empty());
        let empty: [Tool; 0] = [];
        let req = run(
            json!({}),
            &[user("hi")],
            Some(&empty),
            GenerationOptions::NONE,
        )
        .unwrap();
        assert!(req.tools.is_empty());
    }

    #[test]
    fn unsupported_schema_keyword_rejected_before_generation() {
        let mut tool = weather_tool();
        tool.function.name = "edit".into();
        tool.function.parameters = json!({"type":"object","properties":{"x":{"oneOf":[]}}});
        let tools = [tool];
        let e = run(
            json!({}),
            &[user("hi")],
            Some(&tools),
            GenerationOptions::NONE,
        )
        .unwrap_err();
        assert!(matches!(e, LLMError::InvalidRequest(_)));
        let text = msg_text(e);
        assert!(text.contains("edit") && text.contains("oneOf"), "{text}");
    }

    #[test]
    fn per_request_max_tokens_overrides_config_for_that_request_only() {
        let msgs = [user("hi")];
        let with = run(
            json!({"max_tokens": 500}),
            &msgs,
            None,
            GenerationOptions::NONE.with_max_tokens(20),
        )
        .unwrap();
        assert_eq!(with.options.max_tokens, Some(20));
        let without = run(
            json!({"max_tokens": 500}),
            &msgs,
            None,
            GenerationOptions::NONE,
        )
        .unwrap();
        assert_eq!(without.options.max_tokens, Some(500));
    }

    #[test]
    fn reasoning_effort_is_not_sent() {
        let opts = GenerationOptions::NONE.with_reasoning_effort(ReasoningEffort::High);
        let req = run(json!({}), &[user("hi")], None, opts).unwrap();
        assert!(!serde_json::to_string(&req).unwrap().contains("reasoning"));
    }

    #[test]
    fn wait_and_sampling_options_are_carried() {
        let req = run(
            json!({"wait_until_ready": true, "wait_timeout_secs": 9, "temperature": 0.5, "sampling": {"top_p": 0.9, "seed": 3}}),
            &[user("hi")],
            None,
            GenerationOptions::NONE,
        )
        .unwrap();
        assert_eq!(req.wait_timeout_secs, Some(9));
        assert_eq!(req.options.temperature, Some(0.5));
        assert_eq!(req.options.sampling.unwrap().mode, "top_p");
        let off = run(json!({}), &[user("hi")], None, GenerationOptions::NONE).unwrap();
        assert_eq!(off.wait_timeout_secs, None);
    }

    /// The fixtures are read by the Swift `RequestDecodingTests`. Regenerate with
    /// `UPDATE_APPLE_FM_FIXTURES=1 cargo test -p qmt-apple-fm request_fixtures_are_current`.
    #[test]
    fn request_fixtures_are_current() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("swift/Tests/AppleFmShimTests/Fixtures");
        let tools = [weather_tool()];
        let history = [
            user("Weather in Oslo?"),
            ChatMessage::assistant()
                .tool_use("call_1", "get_weather", json!({"city": "Oslo"}))
                .build(),
            ChatMessage::user()
                .tool_result_value(ToolResult::text("call_1", "12°C, cloudy"))
                .build(),
        ];
        let (c1, v1) = cfg(json!({
            "system": ["Be brief."], "temperature": 0.3, "sampling": {"top_k": 40, "seed": 7},
            "max_tokens": 64, "wait_until_ready": true, "wait_timeout_secs": 30,
        }));
        let (c2, v2) = cfg(json!({"model": "content-tagging", "sampling": "greedy"}));
        let out_schema = schema::convert_output(&json!({
            "type": "object",
            "properties": {"title": {"type": "string"}, "tags": {"type": "array", "items": {"type": "string"}}, "kind": {"type": "string", "enum": ["a", "b"]},
                           "child": {"$ref": "#/$defs/Child"}},
            "required": ["title", "tags"],
            "$defs": {"Child": {"type": "object", "properties": {"n": {"type": "integer"}}}}
        }))
        .unwrap();
        let fixtures: Vec<(&str, ShimRequest)> = vec![
            (
                "tool_replay.json",
                build(
                    &c1,
                    &v1,
                    None,
                    &ChatCall::new(&history).tools(&tools),
                    false,
                )
                .unwrap(),
            ),
            (
                "structured_stream.json",
                build(
                    &c2,
                    &v2,
                    Some(&out_schema),
                    &ChatCall::new(&[user("Tag this.")]),
                    true,
                )
                .unwrap(),
            ),
        ];
        for (name, request) in fixtures {
            let mut text = serde_json::to_string_pretty(&request).unwrap();
            text.push('\n');
            let path = dir.join(name);
            if std::env::var_os("UPDATE_APPLE_FM_FIXTURES").is_some() {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(&path, &text).unwrap();
            }
            let on_disk = std::fs::read_to_string(&path).unwrap_or_else(|_| {
                panic!("missing fixture {name}; set UPDATE_APPLE_FM_FIXTURES=1")
            });
            assert_eq!(
                on_disk, text,
                "fixture {name} is stale; set UPDATE_APPLE_FM_FIXTURES=1"
            );
        }
    }
}
