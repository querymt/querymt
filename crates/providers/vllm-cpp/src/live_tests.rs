//! Real-model tests (design D20). Ignored; they need `QMT_RUN_LIVE_VLLM_CPP=1` and
//! print "skipped" and pass without it.
//!
//! They load `Qwen/Qwen3-0.6B` at a fixed revision (about 1.5 GB, downloaded into the
//! Hugging Face cache) unless `QMT_VLLM_CPP_MODEL` names a local copy, on the CPU unless
//! `QMT_VLLM_CPP_DEVICE` selects `auto` or `cuda`. Use `QMT_VLLM_CPP_MAX_MODEL_LEN`
//! only for a separate explicitly sized run when a device budget is unavailable.
//!
//! ```sh
//! QMT_RUN_LIVE_VLLM_CPP=1 cargo nextest run -p qmt-vllm-cpp \
//!   --no-default-features --features native --lib --run-ignored only -E 'test(/live_tests/)'
//! ```

use std::sync::atomic::Ordering;

use futures::StreamExt;
use querymt::LLMProvider;
use querymt::chat::{
    ChatCall, ChatMessage, ChatMessagePartDelta, FinishReason, FunctionTool, GenerationOptions,
    StreamChunk, StructuredStreamEvent as Event, Tool, ToolResultPart, chunk_is_terminal,
};
use querymt::error::{LLMError, ProviderErrorKind};
use querymt::plugin::LLMProviderFactory;
use serde_json::{Value, json};

use crate::VllmCppFactory;

const MODEL: &str = "Qwen/Qwen3-0.6B";
const REVISION: &str = "c1899de289a04d12100db370d81485cdf75e47ca";

fn enabled(test: &str) -> bool {
    let on = std::env::var("QMT_RUN_LIVE_VLLM_CPP").is_ok_and(|v| v == "1");
    if !on {
        println!("skipped {test}: set QMT_RUN_LIVE_VLLM_CPP=1");
    }
    on
}

fn config(extra: &Value) -> String {
    let mut cfg = match std::env::var("QMT_VLLM_CPP_MODEL") {
        Ok(path) => json!({"model": path}),
        Err(_) => json!({"model": MODEL, "revision": REVISION}),
    };
    let device = std::env::var("QMT_VLLM_CPP_DEVICE").unwrap_or_else(|_| "cpu".to_owned());
    let object = cfg.as_object_mut().unwrap();
    object.insert("device".into(), json!(device));
    if let Ok(len) = std::env::var("QMT_VLLM_CPP_MAX_MODEL_LEN") {
        object.insert(
            "max_model_len".into(),
            json!(len.parse::<u32>().expect("context size")),
        );
    }
    object.insert("n_threads".into(), json!(8));
    object.insert("enable_thinking".into(), json!(false));
    object.extend(extra.as_object().unwrap().clone());
    cfg.to_string()
}

fn user(text: &str) -> Vec<ChatMessage> {
    vec![ChatMessage::user().text(text).build()]
}

fn with_max_tokens(messages: &[ChatMessage], max_tokens: u32) -> ChatCall<'_> {
    let mut call = ChatCall::new(messages);
    call.options = GenerationOptions::NONE.with_max_tokens(max_tokens);
    call
}

fn tool(name: &str, properties: &Value, required: &[&str]) -> Tool {
    Tool {
        tool_type: "function".into(),
        function: FunctionTool {
            name: name.into(),
            description: format!("The {name} tool."),
            parameters: json!({"type": "object", "properties": properties, "required": required}),
            strict: None,
        },
    }
}

/// Collect a stream; an error from the call or the stream ends the collection.
async fn collect(
    provider: &dyn LLMProvider,
    call: &ChatCall<'_>,
) -> (Vec<StreamChunk>, Option<LLMError>) {
    let mut stream = match provider.chat_stream(call).await {
        Ok(stream) => stream,
        Err(err) => return (Vec::new(), Some(err)),
    };
    let mut chunks = Vec::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(chunk) => chunks.push(chunk),
            Err(err) => return (chunks, Some(err)),
        }
    }
    (chunks, None)
}

fn finish(chunks: &[StreamChunk]) -> Option<FinishReason> {
    chunks.iter().find_map(|chunk| match chunk {
        StreamChunk::Done { finish_reason } => Some(*finish_reason),
        StreamChunk::Structured(Event::ResponseTerminal { finish_reason, .. }) => *finish_reason,
        _ => None,
    })
}

fn text(chunks: &[StreamChunk]) -> String {
    chunks
        .iter()
        .filter_map(|chunk| match chunk {
            StreamChunk::Text(text)
            | StreamChunk::Structured(Event::MessagePartDelta {
                delta: ChatMessagePartDelta::Text { delta: text },
                ..
            }) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs QMT_RUN_LIVE_VLLM_CPP=1 and a model download"]
async fn small_model_answers_on_cpu() {
    if !enabled("small_model_answers_on_cpu") {
        return;
    }
    let factory = VllmCppFactory::new();
    let provider = factory.from_config(&config(&json!({}))).expect("open");
    let messages = user("What is the sum of 17 and 25?");
    let output = provider
        .chat(&with_max_tokens(&messages, 64))
        .await
        .expect("blocking chat");
    let reply = output.text().unwrap_or_default();
    assert!(reply.contains("42"), "{reply}");
    assert_eq!(output.finish_reason, Some(FinishReason::Stop));
    let usage = output.usage.expect("usage");
    assert!(
        usage.input_tokens > 0 && usage.output_tokens > 0,
        "{usage:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs QMT_RUN_LIVE_VLLM_CPP=1, cached Qwen3 main and a blocked network"]
async fn model_only_configuration_uses_cached_main_without_network() {
    if !enabled("model_only_configuration_uses_cached_main_without_network") {
        return;
    }
    crate::tests::capture_logs();
    let factory = VllmCppFactory::new();
    let provider = factory
        .from_config(&json!({"model": MODEL}).to_string())
        .unwrap();
    let message = user("What is 17 plus 25? Answer with the number only. /no_think");
    let output = provider
        .chat(&with_max_tokens(&message, 128))
        .await
        .unwrap();
    assert!(
        output.text().unwrap_or_default().contains("42"),
        "{output:?}"
    );
    assert!(crate::tests::logged(
        "WARN",
        &format!(
            "Hugging Face Hub is unreachable; using the complete cached revision {MODEL}@main"
        )
    ));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs QMT_RUN_LIVE_VLLM_CPP=1 and a model download"]
async fn second_provider_reuses_the_loaded_engine() {
    if !enabled("second_provider_reuses_the_loaded_engine") {
        return;
    }
    let factory = VllmCppFactory::new();
    let first = factory.from_config(&config(&json!({}))).expect("open");
    let second = factory
        .from_config(&config(&json!({})))
        .expect("open again");
    assert_eq!(factory.loads.load(Ordering::SeqCst), 1);
    for provider in [&first, &second] {
        let messages = user("Say hello.");
        let (chunks, err) = collect(provider.as_ref(), &with_max_tokens(&messages, 32)).await;
        assert!(err.is_none(), "{err:?}");
        assert!(finish(&chunks).is_some());
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs QMT_RUN_LIVE_VLLM_CPP=1 and a model download"]
async fn real_model_streams_one_usage_and_one_done() {
    if !enabled("real_model_streams_one_usage_and_one_done") {
        return;
    }
    let factory = VllmCppFactory::new();
    let provider = factory.from_config(&config(&json!({}))).expect("open");
    let messages = user("Name a primary color.");
    let (chunks, err) = collect(provider.as_ref(), &with_max_tokens(&messages, 64)).await;
    assert!(err.is_none(), "{err:?}");
    assert!(!text(&chunks).is_empty());
    assert_eq!(chunks.iter().filter(|c| chunk_is_terminal(c)).count(), 1);
    let usages = chunks
        .iter()
        .filter(|c| {
            matches!(
                c,
                StreamChunk::Usage(_)
                    | StreamChunk::Structured(Event::ResponseTerminal { usage: Some(_), .. })
            )
        })
        .count();
    assert_eq!(usages, 1);
    assert!(matches!(
        chunks.as_slice(),
        [.., StreamChunk::Usage(_), StreamChunk::Done { .. }]
            | [
                ..,
                StreamChunk::Structured(Event::ResponseTerminal { usage: Some(_), .. })
            ]
    ));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs QMT_RUN_LIVE_VLLM_CPP=1 and a model download"]
async fn real_overlong_prompt_is_a_context_window_error() {
    if !enabled("real_overlong_prompt_is_a_context_window_error") {
        return;
    }
    let factory = VllmCppFactory::new();
    let provider = factory
        .from_config(&config(&json!({"max_model_len": 128})))
        .expect("open");
    let messages = user(&"word ".repeat(400));
    let (_, err) = collect(provider.as_ref(), &with_max_tokens(&messages, 16)).await;
    match err {
        Some(LLMError::ProviderResponseError(failure)) => {
            assert_eq!(failure.kind(), ProviderErrorKind::ContextWindowExceeded);
            assert!(
                failure.message().contains("maximum model length"),
                "{}",
                failure.message()
            );
        }
        other => panic!("expected a context-window error, got {other:?}"),
    }
    let messages = user("Say hi.");
    let (chunks, err) = collect(provider.as_ref(), &with_max_tokens(&messages, 16)).await;
    assert!(err.is_none(), "{err:?}");
    assert!(finish(&chunks).is_some());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs QMT_RUN_LIVE_VLLM_CPP=1 and a model download"]
async fn real_cancelled_stream_frees_the_engine() {
    if !enabled("real_cancelled_stream_frees_the_engine") {
        return;
    }
    let factory = VllmCppFactory::new();
    let provider = factory.from_config(&config(&json!({}))).expect("open");
    let messages = user("Write a long story about a lighthouse keeper.");
    let call = with_max_tokens(&messages, 512);
    let mut stream = provider.chat_stream(&call).await.expect("stream");
    let first = stream.next().await.expect("a first delta");
    assert!(first.is_ok(), "{first:?}");
    drop(stream);
    let messages = user("Say hi.");
    let (chunks, err) = collect(provider.as_ref(), &with_max_tokens(&messages, 16)).await;
    assert!(err.is_none(), "{err:?}");
    assert!(finish(&chunks).is_some());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs QMT_RUN_LIVE_VLLM_CPP=1 and a model download"]
async fn real_concurrent_requests_both_complete() {
    if !enabled("real_concurrent_requests_both_complete") {
        return;
    }
    for seqs in [1, 2] {
        let factory = VllmCppFactory::new();
        let provider = factory
            .from_config(&config(&json!({"max_num_seqs": seqs})))
            .expect("open");
        let a = user("Say hello.");
        let b = user("Name a fruit.");
        let call_a = with_max_tokens(&a, 64);
        let call_b = with_max_tokens(&b, 64);
        let ((one, err_one), (two, err_two)) = futures::join!(
            collect(provider.as_ref(), &call_a),
            collect(provider.as_ref(), &call_b)
        );
        assert!(
            err_one.is_none() && err_two.is_none(),
            "{err_one:?} {err_two:?}"
        );
        assert_eq!(
            finish(&one),
            Some(FinishReason::Stop),
            "max_num_seqs {seqs}"
        );
        assert_eq!(
            finish(&two),
            Some(FinishReason::Stop),
            "max_num_seqs {seqs}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs QMT_RUN_LIVE_VLLM_CPP=1 and a model download"]
async fn real_prefill_cancellation_permits_another_turn() {
    if !enabled("real_prefill_cancellation_permits_another_turn") {
        return;
    }
    crate::tests::capture_logs();
    let factory = VllmCppFactory::new();
    let provider = factory.from_config(&config(&json!({}))).expect("open");
    let window = provider.capabilities().context_window.unwrap().get();
    let words = if std::env::var("QMT_VLLM_CPP_DEVICE").is_ok_and(|d| d != "cpu") {
        32000
    } else {
        2048
    };
    let count = usize::try_from(window.saturating_sub(256))
        .unwrap()
        .min(words);
    let prompt = user(&"word ".repeat(count));
    let mut stream = provider
        .chat_stream(&with_max_tokens(&prompt, 64))
        .await
        .unwrap();
    let first = stream.next().await.unwrap().unwrap();
    assert!(
        matches!(
            first,
            StreamChunk::Structured(Event::ResponseMetadata { usage: None, .. })
        ),
        "expected a prefill keepalive before content, got {first:?}"
    );
    drop(stream);
    let short = user("What is the sum of 17 and 25?");
    let output = provider.chat(&with_max_tokens(&short, 64)).await.unwrap();
    assert!(output.text().unwrap_or_default().contains("42"));
    assert!(crate::tests::logged(
        "DEBUG",
        "generation stopped: the reply is no longer read"
    ));
    assert_eq!(factory.loads.load(Ordering::SeqCst), 1);
    println!(
        "cancelled before content, window {window}, next reply: {:?}",
        output.text()
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs QMT_RUN_LIVE_VLLM_CPP=1 and a model download"]
async fn embedded_chat_has_no_hidden_reply_ceiling() {
    if !enabled("embedded_chat_has_no_hidden_reply_ceiling") {
        return;
    }
    let factory = VllmCppFactory::new();
    let config = config(&json!({"temperature": 0.0}));
    let _provider = factory.from_config(&config).expect("open");
    let engine = std::sync::Arc::clone(&factory.cache.lock().unwrap().as_ref().unwrap().engine);
    let messages = user("What is 17 plus 25?");
    let cfg = crate::VllmCppConfig::from_json(&config).unwrap();
    let request = crate::request::build_request(&cfg, &with_max_tokens(&messages, 4100)).unwrap();
    let mut json: Value = serde_json::from_str(&request.json).unwrap();
    assert_eq!(json["max_tokens"], 4100);
    // Native validates min_tokens <= max_tokens at engine admission, after any
    // server clamp. Probe admission, then cancel: this does not depend on EOS.
    // min_tokens is a native test probe, not a QueryMT configuration key.
    json["min_tokens"] = 4097.into();
    let admitted = tokio::task::spawn_blocking(move || {
        engine
            .driver
            .chat_stream(&json.to_string(), &mut |_| vllm_cpp::StreamControl::Stop)
    })
    .await
    .unwrap()
    .expect("native must admit min_tokens above 4096");
    assert!(admitted.stopped_by_callback);
    println!("native admitted min_tokens=4097 with max_tokens=4100");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs QMT_RUN_LIVE_VLLM_CPP=1 and a model download"]
async fn real_tool_round_trip() {
    if !enabled("real_tool_round_trip") {
        return;
    }
    let factory = VllmCppFactory::new();
    let provider = factory.from_config(&config(&json!({}))).expect("open");
    let tools = [tool(
        "get_weather",
        &json!({"city": {"type": "string"}}),
        &["city"],
    )];
    let messages = user("What is the weather in Paris?");
    let output = provider
        .chat(&with_max_tokens(&messages, 256).tools(&tools))
        .await
        .expect("first reply");
    assert_eq!(
        output.finish_reason,
        Some(FinishReason::ToolCalls),
        "{output:?}"
    );
    let calls: Vec<_> = output.function_calls().cloned().collect();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let call = &calls[0];
    assert_eq!(call.name, "get_weather");
    let arguments: Value = serde_json::from_str(&call.arguments).expect("JSON arguments");
    assert_eq!(arguments["city"], "Paris");
    println!("get_weather({arguments}) -> Sunny, 21 degrees Celsius.");

    let mut history = messages.clone();
    history.push(ChatMessage::from_assistant_output(output.clone()));
    let mut results = ChatMessage::user();
    for call in &calls {
        results = results.tool_result(
            call.call_id.clone(),
            Some(call.name.clone()),
            false,
            vec![ToolResultPart::text("Sunny, 21 degrees Celsius.")],
        );
    }
    history.push(results.build());
    let reply = provider
        .chat(&with_max_tokens(&history, 128).tools(&tools))
        .await
        .expect("second reply");
    assert_eq!(reply.finish_reason, Some(FinishReason::Stop), "{reply:?}");
    assert!(!reply.text().unwrap_or_default().is_empty());
    println!("after tool result: {:?}", reply.text());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs QMT_RUN_LIVE_VLLM_CPP=1 and a model download"]
async fn real_cut_tool_reply_finishes_as_length() {
    if !enabled("real_cut_tool_reply_finishes_as_length") {
        return;
    }
    let factory = VllmCppFactory::new();
    let provider = factory.from_config(&config(&json!({}))).expect("open");
    let tools = [tool(
        "write_file",
        &json!({"path": {"type": "string"}, "content": {"type": "string"}}),
        &["path", "content"],
    )];
    let messages =
        user("Use write_file to write a text of about 200 words about the sea to /tmp/sea.txt.");
    let (chunks, err) = collect(
        provider.as_ref(),
        &with_max_tokens(&messages, 24).tools(&tools),
    )
    .await;
    assert!(err.is_none(), "{err:?}");
    assert!(
        chunks
            .iter()
            .any(|c| matches!(c, StreamChunk::ToolUseStart { .. }))
    );
    assert!(
        !chunks
            .iter()
            .any(|c| matches!(c, StreamChunk::ToolUseComplete { .. }))
    );
    assert_eq!(finish(&chunks), Some(FinishReason::Length));
}
