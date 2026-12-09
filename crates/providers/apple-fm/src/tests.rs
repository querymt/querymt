//! Provider-level tests over a fake shim.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures::StreamExt;
use futures::executor::block_on;
use querymt::chat::{
    ChatCall, ChatMessage, ChatProvider, FinishReason, FunctionTool, GenerationOptions,
    ReasoningEffort, StreamChunk, Tool, ToolResult,
};
use querymt::error::LLMError;
use querymt::plugin::LLMProviderFactory;
use serde_json::{Value, json};

use crate::AppleFmFactory;
use crate::config::AppleFmConfig;
use crate::events::SPOTLIGHT_SOURCES_KEY;
use crate::provider::AppleFmProvider;
use crate::testing::{FakeShim, Script};

const READY: &str = r#"{"state":"ready","spotlight":false}"#;

fn cfg(value: Value) -> AppleFmConfig {
    serde_json::from_value(value).unwrap()
}

fn provider(value: Value, shim: &Arc<FakeShim>) -> Result<AppleFmProvider, LLMError> {
    AppleFmProvider::new(cfg(value), shim.clone())
}

fn fake(availability: &str) -> Arc<FakeShim> {
    FakeShim::new(availability, Script::Events(vec![]))
}

fn user(text: &str) -> ChatMessage {
    ChatMessage::user().text(text).build()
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

fn list(shim: &Arc<FakeShim>) -> Vec<String> {
    let factory = AppleFmFactory::with_shim(shim.clone());
    block_on(factory.list_models("{}")).unwrap()
}

async fn collect(stream: querymt::chat::ChatStream) -> Vec<Result<StreamChunk, LLMError>> {
    stream.collect().await
}

fn chat(p: &AppleFmProvider, msgs: &[ChatMessage]) -> Result<querymt::chat::ChatOutput, LLMError> {
    block_on(p.chat(&ChatCall::new(msgs)))
}

// ---- availability and creation (3.2) ----

#[cfg(not(apple_fm_shim))]
#[test]
fn provider_creation_fails_on_linux() {
    // Runs through the real `unavailable.rs` shim.
    let factory = AppleFmFactory::default();
    let err = factory.from_config("{}").err().expect("creation must fail");
    let text = err.to_string();
    assert!(
        text.contains("Apple Foundation Models need macOS 26 or later on Apple silicon"),
        "{text}"
    );
    assert!(block_on(factory.list_models("{}")).unwrap().is_empty());
}

#[test]
fn models_listed_on_a_ready_mac_with_a_fake() {
    assert_eq!(list(&fake(READY)), ["system", "content-tagging"]);
}

#[test]
fn no_models_listed_when_unavailable() {
    for report in [
        r#"{"state":"unavailable","reason":"unavailable","message":"off"}"#,
        r#"{"state":"not_ready","reason":"model_not_ready","message":"downloading"}"#,
        "not json at all",
    ] {
        assert!(list(&fake(report)).is_empty(), "{report}");
    }
}

#[test]
fn apple_intelligence_turned_off() {
    let shim = fake(
        r#"{"state":"unavailable","reason":"unavailable","message":"Apple Intelligence is turned off. Enable it in System Settings > Apple Intelligence & Siri."}"#,
    );
    let err = provider(json!({}), &shim).err().unwrap().to_string();
    assert!(
        err.contains("System Settings > Apple Intelligence & Siri"),
        "{err}"
    );
}

#[test]
fn model_downloading_without_waiting() {
    let shim = fake(
        r#"{"state":"not_ready","reason":"model_not_ready","message":"The Apple Intelligence model is still downloading or not ready yet."}"#,
    );
    let err = provider(json!({}), &shim).err().unwrap().to_string();
    assert!(err.contains("still downloading or not ready"), "{err}");
    assert!(provider(json!({"wait_until_ready": true}), &shim).is_ok());
}

#[test]
fn ineligible_device_not_waited_for() {
    let shim = fake(
        r#"{"state":"unavailable","reason":"unavailable","message":"This Mac is not eligible for Apple Intelligence."}"#,
    );
    let err = provider(json!({"wait_until_ready": true}), &shim)
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("not eligible"), "{err}");
}

#[test]
fn spotlight_on_macos_26() {
    let dir = tempfile::tempdir().unwrap();
    let shim = fake(READY);
    let err = provider(json!({"spotlight": {"scopes": [dir.path()]}}), &shim)
        .err()
        .unwrap()
        .to_string();
    assert!(
        err.contains("Spotlight search requires macOS 27 or later"),
        "{err}"
    );
    let ok = fake(r#"{"state":"ready","spotlight":true}"#);
    assert!(provider(json!({"spotlight": {"scopes": [dir.path()]}}), &ok).is_ok());
}

#[test]
fn availability_request_carries_model_and_adapter() {
    let dir = tempfile::tempdir().unwrap();
    let adapter = dir.path().join("a.fmadapter");
    std::fs::write(&adapter, b"x").unwrap();
    let shim = fake(READY);
    provider(json!({"adapter_path": adapter}), &shim).unwrap();
    let req: Value = serde_json::from_str(&shim.availability_requests.lock().unwrap()[0]).unwrap();
    assert_eq!(req["model"], "system");
    assert_eq!(req["adapter_path"], json!(adapter));
}

#[test]
fn config_errors_come_before_availability() {
    let shim = fake(READY);
    assert!(provider(json!({"model": "gpt-4o"}), &shim).is_err());
    assert!(shim.availability_requests.lock().unwrap().is_empty());
}

// ---- factory and capabilities (3.4) ----

#[test]
fn factory_identity() {
    let factory = AppleFmFactory::with_shim(fake(READY));
    assert_eq!(factory.name(), "apple_fm");
    assert!(!factory.supports_custom_models());
    let schema: Value = serde_json::from_str(&factory.config_schema()).unwrap();
    assert!(schema["properties"]["wait_until_ready"].is_object());
}

#[test]
fn capabilities_report_streaming_and_max_tokens_only() {
    let shim = fake(r#"{"state":"ready","spotlight":false,"context_size":4096}"#);
    let caps = provider(json!({}), &shim).unwrap().capabilities();
    assert!(caps.streaming);
    assert!(caps.options.max_tokens);
    assert!(!caps.options.reasoning_effort);
    assert!(!caps.prompt_cache.explicit_breakpoints);
    assert!(!caps.tool_updates);
    assert_eq!(caps.context_window.map(|w| w.get()), Some(4096));
}

#[test]
fn reasoning_effort_ignored() {
    let shim = FakeShim::with_events(&[r#"{"type":"done","finish":"stop","text":"ok"}"#]);
    let p = provider(json!({}), &shim).unwrap();
    let msgs = [user("hi")];
    let opts = GenerationOptions::NONE.with_reasoning_effort(ReasoningEffort::High);
    let out = block_on(p.chat(&ChatCall::new(&msgs).options(opts))).unwrap();
    assert_eq!(out.text().as_deref(), Some("ok"));
    assert!(!shim.requests.lock().unwrap()[0].contains("reasoning"));
}

#[test]
fn not_implemented_traits() {
    let p = provider(json!({}), &fake(READY)).unwrap();
    let err = block_on(querymt::embedding::EmbeddingProvider::embed(
        &p,
        vec!["x".into()],
    ));
    assert!(matches!(err, Err(LLMError::NotImplemented(_))));
}

// ---- schema at creation (5.1) ----

#[test]
fn unsupported_output_schema_rejected_at_creation() {
    let shim = fake(READY);
    let err = provider(
        json!({"json_schema": {"name": "o", "schema": {"allOf": [{"type": "object"}]}}}),
        &shim,
    )
    .err()
    .unwrap()
    .to_string();
    assert!(
        err.contains("json_schema") && err.contains("allOf"),
        "{err}"
    );
}

#[test]
fn schema_less_format_leaves_output_free() {
    let shim = FakeShim::with_events(&[r#"{"type":"done","finish":"stop","text":"free"}"#]);
    let p = provider(json!({"json_schema": {"name": "named"}}), &shim).unwrap();
    chat(&p, &[user("hi")]).unwrap();
    assert!(shim.last_request()["output_schema"].is_null());
}

#[test]
fn output_schema_reaches_the_shim() {
    let shim = FakeShim::with_events(&[r#"{"type":"done","finish":"stop","text":"{}"}"#]);
    let p = provider(
        json!({"json_schema": {"name": "o", "schema": {"type":"object","properties":{"title":{"type":"string"}},"required":["title"]}}}),
        &shim,
    )
    .unwrap();
    chat(&p, &[user("hi")]).unwrap();
    assert_eq!(
        shim.last_request()["output_schema"]["root"]["kind"],
        "object"
    );
}

// ---- chat assembly (4.3, 5.3, 7.2) ----

#[test]
fn model_calls_a_tool() {
    let shim = FakeShim::with_events(&[
        r#"{"type":"tool_call","id":"call_abc","name":"get_weather","arguments":"{\"city\": \"Oslo\"}"}"#,
        r#"{"type":"done","finish":"tool_calls","text":""}"#,
    ]);
    let p = provider(json!({}), &shim).unwrap();
    let tools = [weather_tool()];
    let msgs = [user("What is the weather in Oslo?")];
    let out = block_on(p.chat(&ChatCall::new(&msgs).tools(&tools))).unwrap();
    assert_eq!(out.finish_reason, Some(FinishReason::ToolCalls));
    let calls: Vec<_> = out.function_calls().collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "get_weather");
    assert_eq!(calls[0].call_id, "call_abc");
    assert_eq!(calls[0].parse_arguments().unwrap()["city"], "Oslo");
    assert_eq!(shim.last_request()["tools"][0]["name"], "get_weather");
}

#[test]
fn tool_call_after_text_keeps_both_items() {
    let shim = FakeShim::with_events(&[
        r#"{"type":"tool_call","id":"c","name":"get_weather","arguments":"{}"}"#,
        r#"{"type":"done","finish":"tool_calls","text":"Checking now."}"#,
    ]);
    let p = provider(json!({}), &shim).unwrap();
    let out = chat(&p, &[user("w")]).unwrap();
    assert_eq!(out.items.len(), 2);
    assert_eq!(out.text().as_deref(), Some("Checking now."));
}

#[test]
fn tool_result_continues_the_conversation_request_shape() {
    let shim = FakeShim::with_events(&[r#"{"type":"done","finish":"stop","text":"It is 12°C."}"#]);
    let p = provider(json!({}), &shim).unwrap();
    let msgs = [
        user("Weather?"),
        ChatMessage::assistant()
            .tool_use("call_1", "get_weather", json!({"city": "Oslo"}))
            .build(),
        ChatMessage::user()
            .tool_result_value(ToolResult::text("call_1", "12°C, cloudy"))
            .build(),
    ];
    let out = chat(&p, &msgs).unwrap();
    assert_eq!(out.finish_reason, Some(FinishReason::Stop));
    let turns = shim.last_request()["turns"].clone();
    assert_eq!(turns[2]["role"], "tool_result");
    assert_eq!(turns[2]["name"], "get_weather");
}

#[test]
fn shim_errors_surface_as_querymt_errors() {
    let cases = [
        ("context_window", "ContextWindow"),
        ("rate_limited", "RateLimited"),
        ("invalid_request", "InvalidRequest"),
        ("cancelled", "Cancelled"),
        ("not_ready", "ProviderError"),
    ];
    for (kind, expect) in cases {
        let event = format!(r#"{{"type":"error","kind":"{kind}","message":"m"}}"#);
        let shim = FakeShim::with_events(&[&event]);
        let p = provider(json!({}), &shim).unwrap();
        let err = chat(&p, &[user("x")]).unwrap_err();
        let name = match &err {
            LLMError::ProviderResponseError(_) => "ContextWindow",
            LLMError::RateLimited { .. } => "RateLimited",
            LLMError::InvalidRequest(_) => "InvalidRequest",
            LLMError::Cancelled => "Cancelled",
            LLMError::ProviderError(_) => "ProviderError",
            other => panic!("{other:?}"),
        };
        assert_eq!(name, expect, "{kind}");
    }
}

#[test]
fn no_sources_without_spotlight() {
    let shim =
        FakeShim::with_events(&[r#"{"type":"done","finish":"stop","text":"hi","sources":[]}"#]);
    let p = provider(json!({}), &shim).unwrap();
    let out = chat(&p, &[user("hi")]).unwrap();
    assert!(!out.extensions.contains_key(SPOTLIGHT_SOURCES_KEY));
}

#[test]
fn answer_grounded_in_local_files() {
    let dir = tempfile::tempdir().unwrap();
    let shim = FakeShim::new(
        r#"{"state":"ready","spotlight":true}"#,
        Script::Events(vec![
            r#"{"type":"done","finish":"stop","text":"See plan.md","sources":["/docs/plan.md","/docs/b.md"]}"#
                .to_owned(),
        ]),
    );
    let p = provider(
        json!({"spotlight": {"scopes": [dir.path()], "limit": 5}}),
        &shim,
    )
    .unwrap();
    let out = chat(&p, &[user("Which files mention the migration plan?")]).unwrap();
    assert_eq!(out.function_calls().count(), 0);
    assert_eq!(
        out.extensions[SPOTLIGHT_SOURCES_KEY],
        json!(["/docs/plan.md", "/docs/b.md"])
    );
    let spotlight = &shim.last_request()["spotlight"];
    assert_eq!(spotlight["limit"], 5);
    assert_eq!(spotlight["scopes"][0], json!(dir.path()));
}

#[test]
fn spotlight_alongside_function_tools() {
    let dir = tempfile::tempdir().unwrap();
    let shim = FakeShim::new(
        r#"{"state":"ready","spotlight":true}"#,
        Script::Events(vec![
            r#"{"type":"tool_call","id":"c1","name":"get_weather","arguments":"{}"}"#.to_owned(),
            r#"{"type":"done","finish":"tool_calls","text":"","sources":["/a.md"]}"#.to_owned(),
        ]),
    );
    let p = provider(json!({"spotlight": {"scopes": [dir.path()]}}), &shim).unwrap();
    let tools = [weather_tool()];
    let msgs = [user("x")];
    let out = block_on(p.chat(&ChatCall::new(&msgs).tools(&tools))).unwrap();
    assert_eq!(out.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(out.function_calls().count(), 1);
    assert_eq!(out.extensions[SPOTLIGHT_SOURCES_KEY], json!(["/a.md"]));
}

// ---- streaming and cancellation (6.2, 6.3) ----

fn text_of(chunks: &[Result<StreamChunk, LLMError>]) -> String {
    chunks
        .iter()
        .filter_map(|c| match c {
            Ok(StreamChunk::Text(t)) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn deltas_reassemble_the_response() {
    let shim = FakeShim::with_events(&[
        r#"{"type":"delta","text":"Hel"}"#,
        r#"{"type":"delta","text":"lo, "}"#,
        r#"{"type":"delta","text":"world"}"#,
        r#"{"type":"done","finish":"stop","text":"Hello, world"}"#,
    ]);
    let p = provider(json!({}), &shim).unwrap();
    let msgs = [user("hi")];
    let stream = block_on(p.chat_stream(&ChatCall::new(&msgs))).unwrap();
    let chunks = block_on(collect(stream));
    assert_eq!(text_of(&chunks), "Hello, world");
    let dones: Vec<_> = chunks
        .iter()
        .filter_map(|c| match c {
            Ok(StreamChunk::Done { finish_reason }) => Some(*finish_reason),
            _ => None,
        })
        .collect();
    assert_eq!(dones, [FinishReason::Stop]);
    assert!(matches!(chunks.last(), Some(Ok(StreamChunk::Done { .. }))));
    assert!(
        !chunks
            .iter()
            .any(|c| matches!(c, Ok(StreamChunk::Usage(_))))
    );
    assert_eq!(shim.last_request()["stream"], true);
}

#[test]
fn streamed_tool_call() {
    let shim = FakeShim::with_events(&[
        r#"{"type":"tool_call","id":"call_9","name":"get_weather","arguments":"{\"city\": \"Oslo\"}"}"#,
        r#"{"type":"tool_call","id":"call_10","name":"get_weather","arguments":"{}"}"#,
        r#"{"type":"done","finish":"tool_calls","text":""}"#,
    ]);
    let p = provider(json!({}), &shim).unwrap();
    let tools = [weather_tool()];
    let msgs = [user("w")];
    let stream = block_on(p.chat_stream(&ChatCall::new(&msgs).tools(&tools))).unwrap();
    let chunks: Vec<_> = block_on(collect(stream))
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(chunks.len(), 4, "{chunks:?}");
    assert!(
        matches!(&chunks[0], StreamChunk::ToolUseStart { index: 0, id, name } if id == "call_9" && name == "get_weather")
    );
    assert!(
        matches!(&chunks[1], StreamChunk::ToolUseInputDelta { index: 0, partial_json } if partial_json.contains("Oslo"))
    );
    assert!(
        matches!(&chunks[2], StreamChunk::ToolUseComplete { index: 0, tool_call, .. } if tool_call.id == "call_9")
    );
    assert!(matches!(
        &chunks[3],
        StreamChunk::Done {
            finish_reason: FinishReason::ToolCalls
        }
    ));
}

#[test]
fn streaming_requests_carry_no_sources() {
    let dir = tempfile::tempdir().unwrap();
    let shim = FakeShim::new(
        r#"{"state":"ready","spotlight":true}"#,
        Script::Events(vec![
            r#"{"type":"delta","text":"a"}"#.to_owned(),
            r#"{"type":"done","finish":"stop","text":"a","sources":["/x.md"]}"#.to_owned(),
        ]),
    );
    let p = provider(json!({"spotlight": {"scopes": [dir.path()]}}), &shim).unwrap();
    let msgs = [user("x")];
    let stream = block_on(p.chat_stream(&ChatCall::new(&msgs))).unwrap();
    let chunks = block_on(collect(stream));
    assert_eq!(chunks.len(), 2);
    assert!(
        chunks
            .iter()
            .all(|c| matches!(c, Ok(StreamChunk::Text(_) | StreamChunk::Done { .. })))
    );
}

#[test]
fn stream_error_ends_the_stream_with_the_mapped_error() {
    let shim = FakeShim::with_events(&[
        r#"{"type":"delta","text":"a"}"#,
        r#"{"type":"error","kind":"rate_limited","message":"slow"}"#,
    ]);
    let p = provider(json!({}), &shim).unwrap();
    let msgs = [user("x")];
    let stream = block_on(p.chat_stream(&ChatCall::new(&msgs))).unwrap();
    let chunks = block_on(collect(stream));
    assert_eq!(chunks.len(), 2);
    assert!(matches!(chunks[1], Err(LLMError::RateLimited { .. })));
}

#[test]
fn dropped_stream_stops_generation() {
    let shim = FakeShim::new(
        READY,
        Script::UntilCancelled(vec![r#"{"type":"delta","text":"first"}"#.to_owned()]),
    );
    let p = provider(json!({}), &shim).unwrap();
    let msgs = [user("x")];
    let mut stream = block_on(p.chat_stream(&ChatCall::new(&msgs))).unwrap();
    let first = block_on(stream.next()).unwrap().unwrap();
    assert!(matches!(first, StreamChunk::Text(t) if t == "first"));
    assert_eq!(shim.cancels.load(Ordering::SeqCst), 0);
    drop(stream);
    assert_eq!(
        shim.cancels.load(Ordering::SeqCst),
        1,
        "drop cancels the shim request"
    );
    assert_eq!(shim.releases.load(Ordering::SeqCst), 1);
    // A new request starts at once on the same provider.
    *shim.script.lock().unwrap() = Script::Events(vec![
        r#"{"type":"done","finish":"stop","text":"next"}"#.to_owned(),
    ]);
    assert_eq!(chat(&p, &msgs).unwrap().text().as_deref(), Some("next"));
    assert_eq!(shim.requests.lock().unwrap().len(), 2);
}

#[test]
fn dropped_chat_future_cancels_generation() {
    let shim = FakeShim::new(READY, Script::UntilCancelled(vec![]));
    let p = provider(json!({}), &shim).unwrap();
    let msgs = [user("x")];
    block_on(async {
        let call = ChatCall::new(&msgs);
        let mut fut = Box::pin(p.chat(&call));
        assert!(futures::poll!(&mut fut).is_pending());
        drop(fut);
    });
    assert_eq!(shim.cancels.load(Ordering::SeqCst), 1);
}

#[test]
fn finished_requests_are_not_cancelled_on_drop() {
    let shim = FakeShim::with_events(&[r#"{"type":"done","finish":"stop","text":"x"}"#]);
    let p = provider(json!({}), &shim).unwrap();
    chat(&p, &[user("x")]).unwrap();
    assert_eq!(shim.cancels.load(Ordering::SeqCst), 0);
    assert_eq!(shim.releases.load(Ordering::SeqCst), 1);
}

#[test]
fn trailing_assistant_message_is_rejected_before_the_shim() {
    let shim = fake(READY);
    let p = provider(json!({}), &shim).unwrap();
    let err = chat(&p, &[user("a"), ChatMessage::assistant().text("b").build()]).unwrap_err();
    assert!(matches!(err, LLMError::InvalidRequest(_)));
    assert!(shim.requests.lock().unwrap().is_empty());
}

#[test]
fn wait_timeout_is_sent_with_the_request() {
    let shim = FakeShim::with_events(&[r#"{"type":"done","finish":"stop","text":"x"}"#]);
    let p = provider(
        json!({"wait_until_ready": true, "wait_timeout_secs": 42}),
        &shim,
    )
    .unwrap();
    chat(&p, &[user("x")]).unwrap();
    assert_eq!(shim.last_request()["wait_timeout_secs"], 42);
}
