//! Conversation, system prompts, tools and template arguments to the native chat JSON.

use std::collections::HashSet;

use querymt::chat::{
    ChatCall, ChatInputPart, ChatMessage, ChatMessagePart, ChatOutputItem, ChatRole, ToolResultPart,
};
use querymt::error::LLMError;
use serde_json::{Map, Value, json};

use crate::PROVIDER_NAME;
use crate::config::VllmCppConfig;

/// A request ready for the native engine.
#[derive(Debug, Clone)]
pub(crate) struct NativeRequest {
    pub(crate) json: String,
    /// Names of the tools the request offers.
    pub(crate) offered: HashSet<String>,
}

fn attachment_error() -> LLMError {
    LLMError::InvalidRequest(format!(
        "{PROVIDER_NAME}: attachments are not supported (images, audio and files cannot be sent)"
    ))
}

/// Build the native chat request. Fails on input the provider does not support,
/// before anything reaches the native engine.
pub(crate) fn build_request(
    cfg: &VllmCppConfig,
    call: &ChatCall<'_>,
) -> Result<NativeRequest, LLMError> {
    querymt::chat::reject_tool_changes(PROVIDER_NAME, call.messages)?;
    let mut messages = Vec::new();
    if !cfg.system.is_empty() {
        messages.push(json!({"role": "system", "content": cfg.system.join("\n\n")}));
    }
    for message in call.messages {
        push_message(&mut messages, message)?;
    }
    let messages = merge_adjacent_user_messages(messages);

    let mut request = Map::new();
    request.insert("messages".into(), Value::Array(messages));
    request.insert("stream".into(), Value::Bool(true));
    request.insert("stream_options".into(), json!({"include_usage": true}));
    request.insert(
        "max_tokens".into(),
        json!(call.options.max_tokens.unwrap_or(cfg.max_tokens)),
    );
    if let Some(temperature) = cfg.temperature {
        request.insert("temperature".into(), json!(temperature));
    }
    if let Some(top_p) = cfg.top_p {
        request.insert("top_p".into(), json!(top_p));
    }
    for (name, value) in [
        ("top_k", cfg.top_k.map(Value::from)),
        ("min_p", cfg.min_p.map(Value::from)),
        ("seed", cfg.seed.map(Value::from)),
        ("repetition_penalty", cfg.repeat_penalty.map(Value::from)),
        ("presence_penalty", cfg.presence_penalty.map(Value::from)),
        ("frequency_penalty", cfg.frequency_penalty.map(Value::from)),
    ] {
        if let Some(value) = value {
            request.insert(name.into(), value);
        }
    }
    let mut offered = HashSet::new();
    if let Some(tools) = call.tools.filter(|tools| !tools.is_empty()) {
        let tools_json = tools
            .iter()
            .map(|tool| {
                offered.insert(tool.function.name.clone());
                serde_json::to_value(tool)
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| {
                LLMError::InvalidRequest(format!("{PROVIDER_NAME}: tool definition: {err}"))
            })?;
        request.insert("tools".into(), Value::Array(tools_json));
        request.insert("tool_choice".into(), Value::String("auto".into()));
    }
    if let Some(kwargs) = &cfg.chat_template_kwargs {
        request.insert("chat_template_kwargs".into(), Value::Object(kwargs.clone()));
    }
    Ok(NativeRequest {
        json: Value::Object(request).to_string(),
        offered,
    })
}

fn push_message(out: &mut Vec<Value>, message: &ChatMessage) -> Result<(), LLMError> {
    if let Some(output) = message.output() {
        // Reasoning and opaque items are not replayed.
        let mut text = String::new();
        let mut calls = Vec::new();
        for item in &output.items {
            match item {
                ChatOutputItem::Message(item) => {
                    for part in &item.parts {
                        match part {
                            ChatMessagePart::Text { text: t, .. } => text.push_str(t),
                            ChatMessagePart::Refusal { refusal, .. } => text.push_str(refusal),
                            ChatMessagePart::Media(_) => return Err(attachment_error()),
                            ChatMessagePart::Opaque(_) => {}
                        }
                    }
                }
                ChatOutputItem::FunctionCall(call) => calls.push(json!({
                    "id": call.call_id,
                    "type": "function",
                    "function": {"name": call.name, "arguments": call.arguments},
                })),
                ChatOutputItem::Reasoning(_) | ChatOutputItem::Opaque(_) => {}
            }
        }
        if text.is_empty() && calls.is_empty() {
            return Ok(());
        }
        let mut assistant = json!({"role": "assistant", "content": text});
        if !calls.is_empty() {
            assistant["tool_calls"] = Value::Array(calls);
        }
        out.push(assistant);
        return Ok(());
    }

    let role = match message.role {
        ChatRole::User => "user",
        ChatRole::Assistant => "assistant",
    };
    let mut text = String::new();
    let flush = |out: &mut Vec<Value>, text: &mut String| {
        if !text.is_empty() {
            out.push(json!({"role": role, "content": std::mem::take(text)}));
        }
    };
    for part in message.portable_input_parts() {
        match part {
            ChatInputPart::Text { text: t } => text.push_str(&t),
            ChatInputPart::Attachment(_) => return Err(attachment_error()),
            // Rejected by `reject_tool_changes` before this point.
            ChatInputPart::ToolChange(_) => {}
            ChatInputPart::ToolResult(result) => {
                if result
                    .parts
                    .iter()
                    .any(|part| matches!(part, ToolResultPart::Attachment(_)))
                {
                    return Err(attachment_error());
                }
                flush(out, &mut text);
                out.push(json!({
                    "role": "tool",
                    "tool_call_id": result.call_id,
                    "content": result.text_content(),
                }));
            }
        }
    }
    flush(out, &mut text);
    Ok(())
}

/// Join runs of plain user messages: templates that require alternating roles
/// reject two user messages in a row, and the agent can store a harness notice
/// right after a prompt.
fn merge_adjacent_user_messages(messages: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    for message in messages {
        if message["role"] == "user"
            && let Some(last) = out.last_mut()
            && last["role"] == "user"
            && let (Some(previous), Some(next)) =
                (last["content"].as_str(), message["content"].as_str())
        {
            last["content"] = Value::String(format!("{previous}\n\n{next}"));
            continue;
        }
        out.push(message);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt::chat::{
        ChatCall, FunctionTool, GenerationOptions, ReasoningEffort, Tool, ToolChange,
    };
    use serde_json::json;

    pub(crate) fn config(extra: &Value) -> VllmCppConfig {
        let mut base = json!({"model": "owner/repo", "max_model_len": 2048});
        base.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        VllmCppConfig::from_json(&base.to_string()).expect("valid config")
    }

    fn tool(name: &str) -> Tool {
        Tool {
            tool_type: "function".into(),
            function: FunctionTool {
                name: name.into(),
                description: String::new(),
                parameters: json!({"type": "object", "properties": {}}),
                strict: None,
            },
        }
    }

    fn built(cfg: &VllmCppConfig, call: &ChatCall<'_>) -> Value {
        serde_json::from_str(&build_request(cfg, call).expect("request builds").json).unwrap()
    }

    fn history() -> Vec<ChatMessage> {
        vec![
            ChatMessage::user().text("what is x?").build(),
            ChatMessage::assistant()
                .tool_use("call-7", "lookup", json!({"x": 1}))
                .build(),
            ChatMessage::user()
                .tool_result(
                    "call-7".into(),
                    Some("lookup".into()),
                    false,
                    vec![ToolResultPart::text("answer")],
                )
                .build(),
        ]
    }

    #[test]
    fn conversation_is_sent_in_order() {
        let cfg = config(&json!({"system": ["Be brief."]}));
        let messages = history();
        let request = built(&cfg, &ChatCall::new(&messages));
        assert_eq!(
            request["messages"],
            json!([
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": "what is x?"},
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "call-7", "type": "function", "function": {"name": "lookup", "arguments": "{\"x\":1}"}}
                ]},
                {"role": "tool", "tool_call_id": "call-7", "content": "answer"},
            ])
        );
        assert_eq!(request["stream"], json!(true));
        assert_eq!(request["stream_options"], json!({"include_usage": true}));
    }

    #[test]
    fn several_system_prompts_become_one_system_message() {
        let cfg = config(&json!({"system": [
            "Be brief.",
            {"text": "Use tools.", "cache": {"ephemeral": {}}}
        ]}));
        let messages = vec![ChatMessage::user().text("hi").build()];
        let request = built(&cfg, &ChatCall::new(&messages));
        let all = request["messages"].as_array().unwrap();
        assert_eq!(all.iter().filter(|m| m["role"] == "system").count(), 1);
        assert_eq!(
            all[0],
            json!({"role": "system", "content": "Be brief.\n\nUse tools."})
        );
        assert!(!request.to_string().contains("cache"));
    }

    #[test]
    fn reasoning_in_history_is_not_replayed() {
        let cfg = config(&json!({}));
        let messages = vec![
            ChatMessage::user().text("q").build(),
            ChatMessage::assistant()
                .thinking("thought")
                .text("answer")
                .build(),
        ];
        let request = built(&cfg, &ChatCall::new(&messages));
        assert_eq!(
            request["messages"][1],
            json!({"role": "assistant", "content": "answer"})
        );
    }

    #[test]
    fn attachment_is_rejected() {
        let cfg = config(&json!({}));
        let messages = vec![
            ChatMessage::user()
                .text("look")
                .image("image/png".parse().unwrap(), vec![1, 2, 3])
                .build(),
        ];
        let err = build_request(&cfg, &ChatCall::new(&messages)).unwrap_err();
        assert!(
            matches!(&err, LLMError::InvalidRequest(m) if m.contains("attachments are not supported")),
            "{err:?}"
        );
    }

    #[test]
    fn tool_change_message_is_rejected() {
        let cfg = config(&json!({}));
        let messages = vec![
            ChatMessage::user()
                .part(ChatInputPart::ToolChange(ToolChange::default()))
                .build(),
        ];
        let err = build_request(&cfg, &ChatCall::new(&messages)).unwrap_err();
        assert!(
            matches!(&err, LLMError::InvalidRequest(m) if m.contains("vllm_cpp")),
            "{err:?}"
        );
    }

    #[test]
    fn no_tools_means_no_tool_fields() {
        let cfg = config(&json!({}));
        let messages = history();
        let request = built(&cfg, &ChatCall::new(&messages));
        assert!(request.get("tools").is_none());
        assert!(request.get("tool_choice").is_none());
        let empty: [Tool; 0] = [];
        let request = built(&cfg, &ChatCall::new(&messages).tools(&empty));
        assert!(request.get("tools").is_none());

        let tools = [tool("lookup")];
        let request = built(&cfg, &ChatCall::new(&messages).tools(&tools));
        assert_eq!(request["tools"][0]["function"]["name"], json!("lookup"));
        assert_eq!(request["tool_choice"], json!("auto"));
    }

    #[test]
    fn per_request_output_cap_overrides_the_configured_one() {
        let cfg = config(&json!({"max_tokens": 512}));
        let messages = vec![ChatMessage::user().text("hi").build()];
        assert_eq!(
            built(&cfg, &ChatCall::new(&messages))["max_tokens"],
            json!(512)
        );
        let mut call = ChatCall::new(&messages);
        call.options = GenerationOptions::NONE.with_max_tokens(16);
        assert_eq!(built(&cfg, &call)["max_tokens"], json!(16));
    }

    #[test]
    fn output_cap_above_the_native_cap_is_sent_unchanged() {
        let cfg = config(&json!({}));
        let messages = vec![ChatMessage::user().text("hi").build()];
        let mut call = ChatCall::new(&messages);
        call.options = GenerationOptions::NONE.with_max_tokens(20_000);
        assert_eq!(built(&cfg, &call)["max_tokens"], json!(20_000));
    }

    #[test]
    fn reasoning_effort_is_ignored() {
        let cfg = config(&json!({}));
        let messages = vec![ChatMessage::user().text("hi").build()];
        let mut call = ChatCall::new(&messages);
        call.options = GenerationOptions::NONE.with_reasoning_effort(ReasoningEffort::High);
        assert_eq!(built(&cfg, &call), built(&cfg, &ChatCall::new(&messages)));
    }

    #[test]
    fn template_arguments_are_passed_through() {
        let cfg = config(&json!({"chat_template_kwargs": {"enable_thinking": false}}));
        let messages = vec![ChatMessage::user().text("hi").build()];
        assert_eq!(
            built(&cfg, &ChatCall::new(&messages))["chat_template_kwargs"],
            json!({"enable_thinking": false})
        );
    }

    #[test]
    fn unset_template_arguments_send_no_field() {
        let cfg = config(&json!({}));
        let messages = vec![ChatMessage::user().text("hi").build()];
        assert!(
            built(&cfg, &ChatCall::new(&messages))
                .get("chat_template_kwargs")
                .is_none()
        );
    }

    #[test]
    fn adjacent_user_messages_are_joined() {
        let cfg = config(&json!({}));
        let messages = vec![
            ChatMessage::user().text("prompt").build(),
            ChatMessage::user().text("notice").build(),
        ];
        assert_eq!(
            built(&cfg, &ChatCall::new(&messages))["messages"],
            json!([{"role": "user", "content": "prompt\n\nnotice"}])
        );
    }
}
