//! Helpers shared by the integration tests: locating the fixture plugin and loading it through
//! `PluginRegistry` and `NativeLoader`.

#![allow(dead_code)]

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use querymt::LLMProvider;
use querymt::chat::{ChatCall, ChatMessage, StreamChunk};
use querymt::error::LLMError;
use querymt::plugin::LLMProviderFactory;
use querymt::plugin::host::native::NativeLoader;
use querymt::plugin::host::{PluginRegistry, ProviderConfig};
use querymt_native_plugin_fixture::Stats;
pub use querymt_native_plugin_fixture::bench_support::CALL_TIME_LIMIT;
use querymt_native_plugin_fixture::bench_support::{self, text_request};

/// Awaits `future` for at most [`CALL_TIME_LIMIT`] and panics naming `what` when it takes longer,
/// so a call or stream that never ends fails the test instead of hanging it.
pub async fn bounded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(CALL_TIME_LIMIT, future)
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{what} did not finish within {} s",
                CALL_TIME_LIMIT.as_secs()
            )
        })
}

/// The fixture plugin: `QMT_NATIVE_FIXTURE_PATH`, or a nested `cargo build` (optimized when this
/// test binary is).
pub fn fixture_library() -> PathBuf {
    bench_support::fixture_library().unwrap_or_else(|err| panic!("{err}"))
}

/// A providers entry for the fixture, as a config file would spell it.
pub fn entry(name: &str, path: &Path, extra: &serde_json::Value) -> ProviderConfig {
    let mut value = serde_json::json!({
        "name": name,
        "path": path.to_string_lossy(),
        "factory": "fixture",
    });
    if let (Some(map), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
        map.extend(extra.clone());
    }
    serde_json::from_value(value).expect("providers entry")
}

/// A registry with the native loader registered.
pub fn registry() -> PluginRegistry {
    let mut registry = PluginRegistry::empty();
    registry.register_loader(Box::new(NativeLoader));
    registry
}

/// Loads the fixture through a registry.
pub async fn load_entry(config: &ProviderConfig) -> Result<Arc<dyn LLMProviderFactory>, LLMError> {
    bounded(
        "loading the plugin",
        registry().load_and_process_plugin(config),
    )
    .await
}

/// Loads the fixture with default settings.
pub async fn load_factory() -> Arc<dyn LLMProviderFactory> {
    load_entry(&entry(
        "fixture",
        &fixture_library(),
        &serde_json::json!({}),
    ))
    .await
    .unwrap_or_else(|err| panic!("loading the fixture failed: {err}"))
}

/// Opens a provider with `cfg`.
pub fn open(factory: &dyn LLMProviderFactory, cfg: &str) -> Arc<dyn LLMProvider> {
    Arc::from(
        factory
            .from_config(cfg)
            .unwrap_or_else(|err| panic!("opening a provider failed: {err}")),
    )
}

/// Loads the fixture and opens a provider with an empty config.
pub async fn load_provider() -> Arc<dyn LLMProvider> {
    let factory = load_factory().await;
    open(&*factory, "{}")
}

/// Runs a one-message chat within [`CALL_TIME_LIMIT`] and returns the result text.
pub async fn chat_text(provider: &dyn LLMProvider, text: &str) -> Result<String, LLMError> {
    bounded(
        &format!("the chat call {text:?}"),
        chat_text_without_limit(provider, text),
    )
    .await
}

/// [`chat_text`] without the time limit. It needs no async runtime, so a plain thread can drive
/// it with `futures::executor::block_on`.
pub async fn chat_text_without_limit(
    provider: &dyn LLMProvider,
    text: &str,
) -> Result<String, LLMError> {
    let messages = text_request(text);
    let output = provider.chat(&ChatCall::new(&messages)).await?;
    Ok(output.text().unwrap_or_default())
}

/// Counters of the plugin behind `provider`.
pub async fn stats(provider: &dyn LLMProvider) -> Stats {
    bench_support::plugin_stats(provider)
        .await
        .unwrap_or_else(|err| panic!("stats failed: {err}"))
}

/// Starts a stream for `text`.
pub async fn stream(
    provider: &dyn LLMProvider,
    text: &str,
) -> Result<querymt::chat::ChatStream, LLMError> {
    let messages: Vec<ChatMessage> = text_request(text);
    bounded(
        &format!("starting the stream {text:?}"),
        provider.chat_stream(&ChatCall::new(&messages)),
    )
    .await
}

/// The text of a text chunk; panics on any other chunk.
pub fn text_of(chunk: &StreamChunk) -> &str {
    match chunk {
        StreamChunk::Text(text) => text,
        other => panic!("expected a text chunk, got {other:?}"),
    }
}

/// Polls `stats` until `done` holds, failing after `timeout`.
pub async fn wait_for_stats(
    provider: &dyn LLMProvider,
    timeout: Duration,
    what: &str,
    done: impl Fn(&Stats) -> bool,
) -> Stats {
    let start = Instant::now();
    loop {
        let current = stats(provider).await;
        if done(&current) {
            return current;
        }
        assert!(
            start.elapsed() < timeout,
            "timed out waiting for {what}; last stats: {current:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Reads a stream to its end, within [`CALL_TIME_LIMIT`].
pub async fn collect(mut stream: querymt::chat::ChatStream) -> Vec<Result<StreamChunk, LLMError>> {
    bounded("reading the stream to its end", async move {
        let mut items = Vec::new();
        while let Some(item) = stream.next().await {
            items.push(item);
        }
        items
    })
    .await
}
