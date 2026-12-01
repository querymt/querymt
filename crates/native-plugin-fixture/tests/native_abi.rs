//! Integration tests of the native plugin interface: the fixture library is loaded through
//! `PluginRegistry` and `NativeLoader`, and compared with the same provider linked in process.

mod support;

use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Waker};
use std::time::{Duration, Instant};

use futures::StreamExt;
use querymt::chat::{
    ChatCall, ChatMessage, ChatMessagePart, ChatOutput, ChatOutputItem, MediaSource, StreamChunk,
};
use querymt::error::LLMError;
use querymt::plugin::NATIVE_PLUGIN_ABI;
use querymt::plugin::host::native::{NativeLoader, set_plugin_max_log_level};
use querymt::plugin::host::{PluginLoader, PluginType, ProviderPlugin};
use querymt::stt::SttRequest;
use querymt::tts::{TtsRequest, VoiceConfig};
use querymt_native_plugin_fixture::bench_support::{audio, text_request};
use querymt_native_plugin_fixture::{checksum, create_factory};
use serde_json::json;
use support::*;

// ---- loading and factory ------------------------------------------------------------------------

#[tokio::test]
async fn plugin_built_for_the_host_abi_loads() {
    let factory = load_factory().await;
    assert_eq!(factory.name(), "fixture");
    let schema: serde_json::Value =
        serde_json::from_str(&factory.config_schema()).expect("config schema is JSON");
    assert_eq!(schema["type"], "object");
    assert!(factory.supports_custom_models());
    assert_eq!(
        bounded("listing the models", factory.list_models("{}"))
            .await
            .expect("models"),
        ["fixture-model", "fixture-large"]
    );
}

#[tokio::test]
async fn configured_abi_equals_the_host_abi() {
    let config = entry(
        "fixture",
        &fixture_library(),
        &json!({ "plugin_api": NATIVE_PLUGIN_ABI }),
    );
    let factory = load_entry(&config).await.expect("the provider loads");
    assert_eq!(factory.name(), "fixture");
}

#[tokio::test]
async fn provider_is_created_from_a_valid_config() {
    let factory = load_factory().await;
    let provider = open(&*factory, r#"{"provenance": true}"#);
    assert!(provider.capabilities().streaming);
    assert_eq!(chat_text(&*provider, "hello").await.unwrap(), "echo: hello");
    let parts = bounded(
        "the tool call",
        provider.call_tool("lookup", json!({"q": 1})),
    )
    .await
    .expect("call_tool");
    assert_eq!(parts[0].as_text(), Some(r#"lookup:{"q":1}"#));
    let completion = bounded(
        "the completion",
        provider.complete(&querymt::completion::CompletionRequest::new("hi")),
    )
    .await
    .expect("complete");
    assert_eq!(completion.text, "completed: hi");
    let chunks = collect(stream(&*provider, "stream:3").await.unwrap()).await;
    assert_eq!(chunks.len(), 4);
}

#[tokio::test]
async fn plugin_rejects_a_provider_config() {
    let factory = load_factory().await;
    let err = factory
        .from_config(r#"{"bogus": 1}"#)
        .err()
        .expect("the plugin rejects the config");
    match err {
        LLMError::InvalidRequest(message) => {
            assert!(message.contains("invalid fixture config"), "{message}");
            assert!(message.contains("bogus"), "{message}");
        }
        other => panic!("expected the plugin's error kind, got {other:?}"),
    }
}

#[tokio::test]
async fn locked_entry_with_a_different_factory_name() {
    let mut config = entry(
        "llama_cpp",
        &fixture_library(),
        &json!({ "locked": true, "kind": "native" }),
    );
    config.factory = Some("llama_cpp".into());
    let plugin = ProviderPlugin {
        plugin_type: PluginType::Native,
        file_path: fixture_library(),
        manifest_digest: None,
        file_sha256: None,
        annotations: Default::default(),
    };
    let err = bounded(
        "loading the plugin",
        NativeLoader.load_plugin(plugin, &config),
    )
    .await
    .err()
    .expect("loading a locked entry with another factory name fails");
    let message = err.to_string();
    assert!(message.contains("llama_cpp"), "{message}");
    assert!(message.contains("fixture"), "{message}");
}

// ---- round trips -------------------------------------------------------------------------------------

async fn chat_output(provider: &dyn querymt::LLMProvider, messages: &[ChatMessage]) -> ChatOutput {
    bounded("the chat call", provider.chat(&ChatCall::new(messages)))
        .await
        .expect("chat succeeds")
}

#[tokio::test]
async fn chat_result_matches_the_in_process_provider() {
    let native = open(&*load_factory().await, r#"{"provenance": true}"#);
    let local = create_factory()
        .from_config(r#"{"provenance": true}"#)
        .unwrap();
    let messages = text_request("structured:compare");
    let from_plugin = chat_output(&*native, &messages).await;
    let in_process = chat_output(&*local, &messages).await;
    assert_eq!(from_plugin, in_process);
    assert_eq!(from_plugin.usage, in_process.usage);
    assert_eq!(from_plugin.finish_reason, in_process.finish_reason);
    assert!(from_plugin.usage.is_some());
}

#[tokio::test]
async fn binary_audio_crosses_the_interface_unchanged() {
    let provider = load_provider().await;
    // Every byte value, in an order a reorder, truncation or re-encoding would change.
    let request: Vec<u8> = (0..70_000usize).map(|i| (i * 7 % 256) as u8).collect();
    let stt_request = SttRequest::default().audio(request.clone());
    let transcript = bounded("the transcription", provider.transcribe(&stt_request))
        .await
        .expect("transcribe");
    assert_eq!(
        transcript.text,
        format!("{}:{:016x}", request.len(), checksum(&request))
    );

    let tts_request = TtsRequest::new().text("audio:100000");
    let speech = bounded("the speech call", provider.speech(&tts_request))
        .await
        .expect("speech");
    assert_eq!(speech.audio, audio(100_000));
}

#[tokio::test]
async fn inline_media_and_cloned_voice_audio_cross_the_interface_unchanged() {
    let provider = load_provider().await;
    let image: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
    let messages = vec![
        ChatMessage::user()
            .text("look")
            .image("image/png".parse().unwrap(), image.clone())
            .build(),
    ];
    let output = chat_output(&*provider, &messages).await;
    let echoed = output
        .items
        .iter()
        .find_map(|item| match item {
            ChatOutputItem::Message(message) => message.parts.iter().find_map(|part| match part {
                ChatMessagePart::Media(media) => match media.source() {
                    MediaSource::Inline { data } => Some(data.clone()),
                    _ => None,
                },
                _ => None,
            }),
            _ => None,
        })
        .expect("the plugin echoes the inline attachment");
    assert_eq!(echoed, image);

    let reference: Vec<u8> = (0..=255u8).rev().cycle().take(3000).collect();
    let tts_request = TtsRequest::new()
        .text("clone me")
        .voice_config(VoiceConfig::clone_voice(reference.clone(), "transcript"));
    let speech = bounded("the speech call", provider.speech(&tts_request))
        .await
        .expect("speech with a cloned voice");
    assert_eq!(speech.audio, reference);
}

#[tokio::test]
async fn operation_not_implemented_by_the_plugin() {
    let provider = load_provider().await;
    match bounded("the embedding call", provider.embed(vec!["x".into()])).await {
        Err(LLMError::NotImplemented(_)) => {}
        other => panic!("expected NotImplemented, got {other:?}"),
    }
    assert_eq!(
        chat_text(&*provider, "still here").await.unwrap(),
        "echo: still here"
    );
}

#[tokio::test]
async fn output_provenance_is_reported() {
    let factory = load_factory().await;
    let with = open(&*factory, r#"{"provenance": true}"#);
    let without = open(&*factory, "{}");
    let expected = create_factory()
        .from_config(r#"{"provenance": true}"#)
        .unwrap()
        .output_provenance();
    assert!(expected.is_some());
    assert_eq!(with.output_provenance(), expected);
    assert_eq!(without.output_provenance(), None);
}

#[tokio::test]
async fn structured_output_through_a_native_plugin() {
    let provider = load_provider().await;
    let local = create_factory().from_config("{}").unwrap();
    let messages = text_request("structured:items");
    let output = chat_output(&*provider, &messages).await;
    assert_eq!(output, chat_output(&*local, &messages).await);

    let call = output
        .items
        .iter()
        .find_map(|item| match item {
            ChatOutputItem::FunctionCall(call) => Some(call),
            _ => None,
        })
        .expect("function call item");
    // Raw argument text, with its odd spacing, is preserved byte for byte.
    assert_eq!(call.arguments, "{\"q\":  \"fixture\" ,\"n\":1}");
    assert_eq!(call.extensions["fixture_sig"], "sig-1");
    assert!(
        output
            .items
            .iter()
            .any(|item| matches!(item, ChatOutputItem::Reasoning(r) if r.encrypted_content.as_deref() == Some("encrypted-state")))
    );
    assert!(
        output
            .items
            .iter()
            .any(|item| matches!(item, ChatOutputItem::Opaque(o) if o.payload == json!({"k": 1})))
    );
}

// ---- streams, cancellation, flow control ---------------------------------------------------------

fn chunk_label(index: u64) -> String {
    format!("{index:0>16}")
}

#[tokio::test]
async fn stream_delivers_chunks_in_order() {
    let provider = load_provider().await;
    let items = collect(stream(&*provider, "stream:50").await.unwrap()).await;
    assert_eq!(items.len(), 51);
    for (index, item) in items[..50].iter().enumerate() {
        assert_eq!(text_of(item.as_ref().unwrap()), chunk_label(index as u64));
    }
    assert!(matches!(
        items[50].as_ref().unwrap(),
        StreamChunk::Done { .. }
    ));
}

#[tokio::test]
async fn dropping_a_stream_stops_plugin_generation() {
    let provider = load_provider().await;
    let before = stats(&*provider).await;
    let mut chunks = stream(&*provider, "stream:10000000").await.unwrap();
    for _ in 0..3 {
        bounded("the next chunk", chunks.next())
            .await
            .expect("chunk")
            .expect("ok");
    }
    drop(chunks);
    let after = wait_for_stats(
        &*provider,
        Duration::from_secs(5),
        "the cancellation",
        |s| s.cancellations > before.cancellations && s.calls_in_flight == 0,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let later = stats(&*provider).await;
    assert_eq!(
        later.chunks_produced, after.chunks_produced,
        "generation continued"
    );
    assert!(later.chunks_produced - before.chunks_produced < 10_000_000);
}

#[tokio::test]
async fn dropping_an_in_flight_call_cancels_it() {
    let provider = load_provider().await;
    let before = stats(&*provider).await;
    let messages = text_request("sleep:30000");
    let chat_call = ChatCall::new(&messages);
    let call = provider.chat(&chat_call);
    let result = tokio::time::timeout(Duration::from_millis(200), call).await;
    assert!(result.is_err(), "the call should still be pending");
    wait_for_stats(
        &*provider,
        Duration::from_secs(5),
        "the cancellation",
        |s| s.cancellations == before.cancellations + 1 && s.calls_in_flight == 0,
    )
    .await;
    assert_eq!(chat_text(&*provider, "after").await.unwrap(), "echo: after");
}

#[tokio::test(flavor = "current_thread")]
async fn slow_plugin_call_does_not_block_the_host_executor() {
    let provider = load_provider().await;
    let ticks = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let ticker = {
        let ticks = Arc::clone(&ticks);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(25)).await;
                ticks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        })
    };
    let started = Instant::now();
    // Several seconds, as the scenario says: the 25 ms ticker would make about 120 ticks.
    let text = chat_text(&*provider, "sleep:3000").await.unwrap();
    assert_eq!(text, "slept:3000");
    assert!(started.elapsed() >= Duration::from_millis(2900));
    ticker.abort();
    let seen = ticks.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        seen >= 60,
        "the executor made only {seen} ticks during the call"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_calls_leave_no_bookkeeping_behind() {
    let provider = load_provider().await;
    let ping = text_request("ping");
    let stream_request = text_request("stream:20");
    let waker = Waker::noop();
    bounded("the 10 000 dropped calls and streams", async {
        for i in 0..10_000u64 {
            match i % 5 {
                // Dropped before it starts: the call is never issued.
                0 => drop(provider.chat(&ChatCall::new(&ping))),
                // Issued by one poll, then dropped while pending.
                1 => {
                    let chat_call = ChatCall::new(&ping);
                    let call = provider.chat(&chat_call);
                    let mut call = std::pin::pin!(call);
                    let _ = call.as_mut().poll(&mut Context::from_waker(waker));
                }
                // Dropped after a varying wait, around the moment it completes.
                2 | 3 => {
                    let wait = Duration::from_micros(i % 400);
                    let _ = tokio::time::timeout(wait, provider.chat(&ChatCall::new(&ping))).await;
                }
                // A stream read for a varying number of items.
                _ => {
                    let mut chunks = provider
                        .chat_stream(&ChatCall::new(&stream_request))
                        .await
                        .expect("stream");
                    for _ in 0..(i % 23) {
                        if chunks.next().await.is_none() {
                            break;
                        }
                    }
                }
            }
        }
    })
    .await;
    let end = wait_for_stats(
        &*provider,
        Duration::from_secs(10),
        "no call in flight",
        |s| s.calls_in_flight == 0,
    )
    .await;
    assert_eq!(end.calls_in_flight, 0);
    assert_eq!(chat_text(&*provider, "after").await.unwrap(), "echo: after");
}

/// Waits until the produced count stops changing and returns it.
async fn settled_chunks(provider: &dyn querymt::LLMProvider) -> u64 {
    let mut last = stats(provider).await.chunks_produced;
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let now = stats(provider).await.chunks_produced;
        if now == last {
            return now;
        }
        last = now;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_consumer_pauses_the_plugin_stream() {
    const TOTAL: u64 = 100_000;
    let provider = load_provider().await;
    let before = stats(&*provider).await.chunks_produced;
    let mut chunks = stream(&*provider, &format!("stream:{TOTAL}"))
        .await
        .unwrap();
    let produced = settled_chunks(&*provider).await - before;
    assert!(
        produced <= 1024,
        "{produced} chunks produced before the host read"
    );
    assert!(produced > 0);

    // A paused stream that is never resumed would leave this read waiting.
    let received = bounded("reading the paused stream to its end", async {
        let mut received = 0u64;
        while let Some(item) = chunks.next().await {
            match item.unwrap() {
                StreamChunk::Text(text) => {
                    assert_eq!(text, chunk_label(received));
                    received += 1;
                }
                StreamChunk::Done { .. } => break,
                other => panic!("unexpected chunk {other:?}"),
            }
        }
        assert!(chunks.next().await.is_none());
        received
    })
    .await;
    assert_eq!(received, TOTAL);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paused_stream_is_cancelled() {
    let provider = load_provider().await;
    let before = stats(&*provider).await;
    let chunks = stream(&*provider, "stream:100000").await.unwrap();
    let paused_at = settled_chunks(&*provider).await;
    assert!(paused_at - before.chunks_produced <= 1024);
    drop(chunks);
    wait_for_stats(
        &*provider,
        Duration::from_secs(5),
        "the cancellation",
        |s| s.cancellations > before.cancellations && s.calls_in_flight == 0,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(stats(&*provider).await.chunks_produced, paused_at);
}

// ---- errors, panics, runtime ---------------------------------------------------------------------

#[tokio::test]
async fn rate_limit_error_keeps_its_retry_delay() {
    let provider = load_provider().await;
    match chat_text(&*provider, "rate_limited:30").await {
        Err(LLMError::RateLimited {
            retry_after_secs, ..
        }) => assert_eq!(retry_after_secs, Some(30)),
        other => panic!("expected a rate-limited error, got {other:?}"),
    }
    match stream(&*provider, "rate_limited:30").await {
        Err(LLMError::RateLimited {
            retry_after_secs, ..
        }) => assert_eq!(retry_after_secs, Some(30)),
        other => panic!("expected a rate-limited error, got {:?}", other.err()),
    }
}

#[tokio::test]
async fn panicking_chat_call() {
    let provider = load_provider().await;
    match chat_text(&*provider, "panic").await {
        Err(LLMError::PluginError(message)) => assert!(message.contains("boom"), "{message}"),
        other => panic!("expected a plugin error, got {other:?}"),
    }
    assert_eq!(chat_text(&*provider, "next").await.unwrap(), "echo: next");
}

#[tokio::test]
async fn panic_while_streaming() {
    let provider = load_provider().await;
    let items = collect(stream(&*provider, "panic_after:2").await.unwrap()).await;
    assert_eq!(items.len(), 3, "{items:?}");
    assert_eq!(text_of(items[0].as_ref().unwrap()), chunk_label(0));
    assert_eq!(text_of(items[1].as_ref().unwrap()), chunk_label(1));
    match &items[2] {
        Err(LLMError::PluginError(message)) => assert!(message.contains("boom"), "{message}"),
        other => panic!("expected a plugin error, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_spawns_async_tasks() {
    let provider = load_provider().await;
    let from_task = {
        let provider = Arc::clone(&provider);
        tokio::spawn(async move { chat_text(&*provider, "spawn").await })
            .await
            .unwrap()
    };
    assert_eq!(from_task.unwrap(), "spawned:42");

    let from_thread = {
        let provider = Arc::clone(&provider);
        // A plain thread without an async runtime; the channel bounds the wait for it.
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let text = futures::executor::block_on(chat_text_without_limit(&*provider, "spawn"));
            let _ = sender.send(text);
        });
        receiver
            .recv_timeout(CALL_TIME_LIMIT)
            .expect("the call from a plain thread ends in time")
    };
    assert_eq!(from_thread.unwrap(), "spawned:42");
}

#[tokio::test]
async fn plugin_runtime_worker_count_is_capped() {
    let provider = load_provider().await;
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    assert_eq!(stats(&*provider).await.worker_threads, cpus.min(4));
}

// ---- logging ---------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Record {
    level: log::Level,
    target: String,
    message: String,
}

struct Capture {
    records: Mutex<Vec<Record>>,
}

impl log::Log for Capture {
    fn enabled(&self, _metadata: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        if record.target() == "panic_target" {
            panic!("the host logger panics on this record");
        }
        self.records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Record {
                level: record.level(),
                target: record.target().to_string(),
                message: record.args().to_string(),
            });
    }

    fn flush(&self) {}
}

fn capture(level: log::LevelFilter) -> &'static Capture {
    static CAPTURE: OnceLock<Capture> = OnceLock::new();
    let capture = CAPTURE.get_or_init(|| Capture {
        records: Mutex::new(Vec::new()),
    });
    let _ = log::set_logger(capture);
    log::set_max_level(level);
    capture
}

fn records_for(capture: &Capture, target: &str) -> Vec<Record> {
    capture
        .records
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|record| record.target == target)
        .cloned()
        .collect()
}

#[tokio::test]
async fn plugin_warning_appears_in_host_logs() {
    let capture = capture(log::LevelFilter::Info);
    let provider = load_provider().await;
    chat_text(&*provider, "log:warn:llama_cpp::model")
        .await
        .unwrap();
    let records = records_for(capture, "llama_cpp::model");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].level, log::Level::Warn);
    assert_eq!(records[0].message, "fixture log at WARN");
}

#[tokio::test]
async fn records_above_the_host_level_are_not_forwarded() {
    let capture = capture(log::LevelFilter::Info);
    let provider = load_provider().await;
    chat_text(&*provider, "log:trace:quiet_target")
        .await
        .unwrap();
    // A record at the host level proves the path works and that the trace record was ahead of it.
    chat_text(&*provider, "log:info:loud_target").await.unwrap();
    assert_eq!(records_for(capture, "loud_target").len(), 1);
    assert!(records_for(capture, "quiet_target").is_empty());
}

#[tokio::test]
async fn host_raises_the_plugin_log_level_after_load() {
    let capture = capture(log::LevelFilter::Info);
    let provider = load_provider().await;
    chat_text(&*provider, "log:debug:before_raise")
        .await
        .unwrap();
    assert!(records_for(capture, "before_raise").is_empty());

    log::set_max_level(log::LevelFilter::Debug);
    set_plugin_max_log_level(log::LevelFilter::Debug);
    chat_text(&*provider, "log:debug:after_raise")
        .await
        .unwrap();
    let records = records_for(capture, "after_raise");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].level, log::Level::Debug);
}

#[tokio::test]
async fn host_logger_panics_on_a_plugin_record() {
    let capture = capture(log::LevelFilter::Info);
    let provider = load_provider().await;
    let text = chat_text(&*provider, "log:error:panic_target").await;
    assert_eq!(text.unwrap(), "logged");
    // The process and the plugin keep working, and later records still arrive.
    chat_text(&*provider, "log:error:after_panic")
        .await
        .unwrap();
    assert_eq!(records_for(capture, "after_panic").len(), 1);
}

// ---- lifetime ----------------------------------------------------------------------------------------

#[tokio::test]
async fn provider_outlives_its_factory() {
    let provider = {
        let registry = registry();
        let config = entry("fixture", &fixture_library(), &json!({}));
        let factory = bounded(
            "loading the plugin",
            registry.load_and_process_plugin(&config),
        )
        .await
        .unwrap();
        let provider = open(&*factory, "{}");
        // The factory and the registry that loaded it go away; the provider stays.
        drop(factory);
        drop(registry);
        provider
    };
    assert_eq!(chat_text(&*provider, "alive").await.unwrap(), "echo: alive");
    let items = collect(stream(&*provider, "stream:5").await.unwrap()).await;
    assert_eq!(items.len(), 6);
}

/// Dropping the last factory proxy frees what the plugin's factory owns before the drop
/// returns, after the providers closed earlier, so nothing the plugin caches (a GPU model, for
/// example) is still alive when the process exits. A later load creates a new factory.
#[tokio::test]
async fn dropping_the_last_factory_releases_it() {
    let factory = load_factory().await;
    let slow = factory.from_config(r#"{"slow_drop_ms": 300}"#).unwrap();
    let before = stats(&*slow).await;

    drop(slow);
    drop(factory);

    let factory = load_factory().await;
    let provider = open(&*factory, "{}");
    let after = stats(&*provider).await;
    assert_eq!(
        after.providers_released,
        before.providers_released + 1,
        "the slow provider was released before the factory"
    );
    assert_eq!(after.factories_released, before.factories_released + 1);
    assert_eq!(after.init_calls, before.init_calls + 1);
}

/// A cancelled stream that holds the last reference to a closed provider is drained by the
/// factory release: the provider's destructor has run before the factory drop returns.
#[tokio::test]
async fn dropping_the_last_factory_drains_cancelled_streams() {
    let factory = load_factory().await;
    // Long enough that reading the stats below beats the destructor unless the release waited.
    let slow = factory.from_config(r#"{"slow_drop_ms": 2000}"#).unwrap();
    let before = stats(&*slow).await;
    let mut chunks = stream(&*slow, "stream:100000").await.unwrap();
    assert!(bounded("the first chunk", chunks.next()).await.is_some());

    drop(slow);
    // Let the plugin release its registry reference, so the stream's job is the last owner.
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Dropping the unfinished stream cancels it; its job still owns the provider.
    drop(chunks);
    drop(factory);

    let factory = load_factory().await;
    let provider = open(&*factory, "{}");
    let after = stats(&*provider).await;
    assert_eq!(
        after.providers_released,
        before.providers_released + 1,
        "the provider held by the cancelled stream was released before the factory"
    );
    assert_eq!(after.factories_released, before.factories_released + 1);
}

#[tokio::test]
async fn same_library_configured_twice() {
    let path = fixture_library();
    // The second entry spells the same file differently; the loaded library is found by its
    // canonical path.
    let dotted = path
        .parent()
        .expect("library directory")
        .join(".")
        .join(path.file_name().expect("library file name"));
    let first = load_entry(&entry("first", &path, &json!({})))
        .await
        .unwrap();
    let second = load_entry(&entry("second", &dotted, &json!({})))
        .await
        .unwrap();
    let a = open(&*first, "{}");
    let b = open(&*second, "{}");
    assert_eq!(stats(&*a).await.init_calls, 1);
    assert_eq!(stats(&*b).await.init_calls, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn dropping_a_provider_does_not_block_the_host_thread() {
    let factory = load_factory().await;
    let slow = factory.from_config(r#"{"slow_drop_ms": 2000}"#).unwrap();
    let observer = open(&*factory, "{}");
    let released_before = stats(&*observer).await.providers_released;

    let ticks = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let ticker = {
        let ticks = Arc::clone(&ticks);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(20)).await;
                ticks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        })
    };
    let started = Instant::now();
    drop(slow);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "dropping the provider took {:?}",
        started.elapsed()
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(ticks.load(std::sync::atomic::Ordering::SeqCst) >= 5);
    ticker.abort();

    wait_for_stats(&*observer, Duration::from_secs(10), "the release", |s| {
        s.providers_released == released_before + 1
    })
    .await;
}

#[tokio::test]
async fn stream_outlives_its_dropped_provider() {
    let factory = load_factory().await;
    let provider = factory.from_config("{}").unwrap();
    let mut chunks = stream(&*provider, "stream:3000").await.unwrap();
    assert!(bounded("the first chunk", chunks.next()).await.is_some());
    drop(provider);
    let (received, terminal) = bounded("reading the stream to its end", async {
        let mut received = 1u64;
        let mut terminal = false;
        while let Some(item) = chunks.next().await {
            match item.unwrap() {
                StreamChunk::Text(_) => received += 1,
                StreamChunk::Done { .. } => terminal = true,
                other => panic!("unexpected chunk {other:?}"),
            }
        }
        (received, terminal)
    })
    .await;
    assert_eq!(received, 3000);
    assert!(terminal);
}

// ---- plugins built differently (ignored: they need QMT_NATIVE_FIXTURE_PATH) ----------------------

/// A chat, a stream, an error and a log record through the plugin behind `provider`.
async fn exercise_plugin(provider: &dyn querymt::LLMProvider, capture: &Capture, target: &str) {
    assert_eq!(chat_text(provider, "hello").await.unwrap(), "echo: hello");

    let items = collect(stream(provider, "stream:40").await.unwrap()).await;
    assert_eq!(items.len(), 41);
    for (index, item) in items[..40].iter().enumerate() {
        assert_eq!(text_of(item.as_ref().unwrap()), chunk_label(index as u64));
    }

    match chat_text(provider, "rate_limited:7").await {
        Err(LLMError::RateLimited {
            retry_after_secs, ..
        }) => assert_eq!(retry_after_secs, Some(7)),
        other => panic!("expected a rate-limited error, got {other:?}"),
    }

    chat_text(provider, &format!("log:warn:{target}"))
        .await
        .unwrap();
    let records = records_for(capture, target);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].level, log::Level::Warn);
}

fn require_external_plugin() {
    assert!(
        std::env::var_os("QMT_NATIVE_FIXTURE_PATH").is_some(),
        "this test needs QMT_NATIVE_FIXTURE_PATH to name a plugin built by another compiler or \
         with other flags"
    );
}

#[tokio::test]
#[ignore = "needs QMT_NATIVE_FIXTURE_PATH, a plugin built by a different compiler release"]
async fn plugin_built_with_a_different_compiler_release() {
    require_external_plugin();
    let capture = capture(log::LevelFilter::Info);
    let provider = load_provider().await;
    let plugin = stats(&*provider).await;
    assert_ne!(
        plugin.rustc,
        querymt_native_plugin_fixture::FIXTURE_RUSTC,
        "the plugin was built by the same compiler as this test"
    );
    exercise_plugin(&*provider, capture, "cross_compiler").await;
}

#[tokio::test]
#[ignore = "needs QMT_NATIVE_FIXTURE_PATH, a plugin built with randomized type layout"]
async fn plugin_built_with_randomized_type_layout() {
    require_external_plugin();
    let capture = capture(log::LevelFilter::Info);
    let provider = load_provider().await;
    let plugin = stats(&*provider).await;
    assert!(
        plugin.randomized_layout,
        "the plugin was not built with randomized type layout"
    );
    exercise_plugin(&*provider, capture, "randomized_layout").await;
}
