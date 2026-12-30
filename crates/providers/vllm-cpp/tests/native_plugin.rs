//! Loads the built `vllm_cpp` cdylib through the host's native loader.
//!
//! Ignored: build the plugin first and point `QMT_VLLM_CPP_PLUGIN` at it:
//!
//! ```sh
//! cargo build -p qmt-vllm-cpp --no-default-features --features native
//! QMT_VLLM_CPP_PLUGIN=<target>/debug/libqmt_vllm_cpp.so \
//!   cargo nextest run -p qmt-vllm-cpp --no-default-features --features native \
//!   --test native_plugin --run-ignored only
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;

use querymt::plugin::host::native::NativeLoader;
use querymt::plugin::host::{PluginLoader, PluginType, ProviderConfig, ProviderPlugin};
use serde_json::{Value, json};

async fn load(path: PathBuf) -> std::sync::Arc<dyn querymt::plugin::LLMProviderFactory> {
    let config = ProviderConfig {
        name: "vllm_cpp".to_owned(),
        path: path.display().to_string(),
        ..ProviderConfig::default()
    };
    let plugin = ProviderPlugin {
        plugin_type: PluginType::Native,
        file_path: path,
        manifest_digest: None,
        file_sha256: None,
        annotations: BTreeMap::new(),
    };
    NativeLoader
        .load_plugin(plugin, &config)
        .await
        .expect("the plugin loads")
}

#[tokio::test]
#[ignore = "needs QMT_VLLM_CPP_PLUGIN pointing at the built plugin"]
async fn built_plugin_describes_itself() {
    let Some(path) = std::env::var_os("QMT_VLLM_CPP_PLUGIN").map(PathBuf::from) else {
        println!("skipped: QMT_VLLM_CPP_PLUGIN is not set");
        return;
    };
    let factory = load(path).await;
    assert_eq!(factory.name(), "vllm_cpp");
    assert!(factory.supports_custom_models());
    let schema: Value = serde_json::from_str(&factory.config_schema()).unwrap();
    assert!(schema["properties"].get("model").is_some());
    assert!(schema["properties"].get("max_model_len").is_some());
    assert_eq!(schema["additionalProperties"], json!(false));
    let models = factory
        .list_models(&json!({"model": "Qwen/Qwen3-0.6B", "max_model_len": 2048}).to_string())
        .await
        .unwrap();
    assert_eq!(models, vec!["Qwen/Qwen3-0.6B".to_owned()]);
}

/// Exercise FirstEvent through the actual cdylib. Use a slow CPU prefill with
/// VT_SERVER_SSE_PING_S=1 to require the metadata path, not a timing assertion.
#[tokio::test]
#[ignore = "needs a built plugin, QMT_RUN_LIVE_VLLM_CPP=1 and local Qwen3-0.6B"]
async fn packaged_chat_cancellation_and_reuse() {
    use futures::StreamExt;
    use querymt::chat::{
        ChatCall, ChatMessage, ChatStreamAccumulator, ChatStreamFinish, StreamChunk,
        StructuredStreamEvent,
    };
    use querymt::error::{LLMError, ProviderErrorKind};

    if std::env::var("QMT_RUN_LIVE_VLLM_CPP").as_deref() != Ok("1") {
        return;
    }
    let model = PathBuf::from(std::env::var_os("QMT_VLLM_CPP_MODEL").expect("local model"));
    assert!(model.is_dir());
    let factory = load(
        std::env::var_os("QMT_VLLM_CPP_PLUGIN")
            .expect("plugin")
            .into(),
    )
    .await;
    let device = std::env::var("QMT_VLLM_CPP_DEVICE").unwrap_or_else(|_| "cpu".into());
    let cfg = json!({
        "model": model, "offline": true, "device": device,
        "max_model_len": 2048, "num_blocks": 65, "max_tokens": 128,
        "temperature": 0.0, "tool_parser": "kolibri1",
        "chat_template_kwargs": {"enable_thinking": false}
    });
    let provider = factory.from_config(&cfg.to_string()).unwrap();
    let user = |text: &str| [ChatMessage::user().text(text).build()];
    let short = user("What is the sum of 17 and 25?");
    let answer = provider.chat(&ChatCall::new(&short)).await.unwrap();
    println!("blocking: {:?} {:?}", answer.text(), answer.usage);
    assert!(answer.text().unwrap().contains("42"));
    assert!(answer.usage.unwrap().input_tokens > 0);

    let long = user(&"word ".repeat(2200));
    let error = match provider.chat_stream(&ChatCall::new(&long)).await {
        Err(error) => error,
        Ok(mut stream) => stream.next().await.expect("overflow result").unwrap_err(),
    };
    assert!(
        matches!(&error, LLMError::ProviderResponseError(failure) if failure.kind() == ProviderErrorKind::ContextWindowExceeded),
        "{error:?}"
    );

    let prompt = user(&format!(
        "{} Write a long story about the ocean.",
        "word ".repeat(1750)
    ));
    let mut stream = provider.chat_stream(&ChatCall::new(&prompt)).await.unwrap();
    let first = stream.next().await.unwrap().unwrap();
    println!("first: {first:?}");
    if device == "cpu" && std::env::var("VT_SERVER_SSE_PING_S").as_deref() == Ok("1") {
        assert!(matches!(
            first,
            StreamChunk::Structured(StructuredStreamEvent::ResponseMetadata { usage: None, .. })
        ));
    }
    drop(stream);

    let story = user("Write a long story about a lighthouse keeper.");
    let mut stream = provider.chat_stream(&ChatCall::new(&story)).await.unwrap();
    loop {
        match stream.next().await.unwrap().unwrap() {
            StreamChunk::Text(text) if !text.is_empty() => break,
            StreamChunk::Structured(StructuredStreamEvent::MessagePartDelta { .. }) => break,
            _ => {}
        }
    }
    drop(stream);
    let mut stream = provider.chat_stream(&ChatCall::new(&short)).await.unwrap();
    let mut reply = ChatStreamAccumulator::new();
    while let Some(chunk) = stream.next().await {
        reply.push(&chunk.unwrap()).unwrap();
    }
    let ChatStreamFinish::Completed(answer) = reply.finish() else {
        panic!("expected a completed reply")
    };
    println!("streaming: {:?} {:?}", answer.text(), answer.usage);
    assert!(answer.text().unwrap().contains("42"));
    assert!(answer.usage.unwrap().output_tokens > 0);

    let weather = user("What is the weather in Paris?");
    let tools = [querymt::chat::Tool {
        tool_type: "function".into(),
        function: querymt::chat::FunctionTool {
            name: "get_weather".into(),
            description: "The get_weather tool.".into(),
            parameters: json!({
                "type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]
            }),
            strict: None,
        },
    }];
    let output = provider
        .chat(&ChatCall::new(&weather).tools(&tools))
        .await
        .unwrap();
    assert_eq!(
        output.finish_reason,
        Some(querymt::chat::FinishReason::ToolCalls)
    );
    let mut calls = output.function_calls();
    let call = calls.next().expect("weather call");
    assert_eq!(call.name, "get_weather");
    let args: Value = serde_json::from_str(&call.arguments).unwrap();
    println!("weather arguments: {args}");
    assert_eq!(args["city"], "Paris");
    assert!(calls.next().is_none());
}
