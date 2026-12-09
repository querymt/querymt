//! Deterministic native plugin for testing and benchmarking the native plugin ABI.
//!
//! The crate builds as a `cdylib` (the plugin itself, exported through
//! [`querymt::export_native_plugin!`]) and as an `rlib` (so tests and the benchmark can
//! call the very same provider in process through [`create_factory`]).
//!
//! The provider is driven by the text of the last chat message:
//!
//! | text                      | behavior                                                        |
//! |---------------------------|-----------------------------------------------------------------|
//! | `stream:N[:BYTES]`        | streamed chat of `N` text chunks of `BYTES` bytes (default 16)  |
//! | `panic`                   | panics with `boom`                                              |
//! | `panic_after:N`           | streams `N` chunks, then panics                                 |
//! | `sleep:MS`                | waits `MS` milliseconds, then answers                           |
//! | `spawn`                   | awaits a `tokio::spawn`ed task                                  |
//! | `rate_limited:SECS`       | fails with a rate-limited error carrying `SECS` retry delay     |
//! | `log:LEVEL[:TARGET]`      | logs one record, then answers                                   |
//! | `stats`                   | answers with the fixture's counters as JSON ([`Stats`])         |
//! | `structured[:TEXT]`       | answers with item-aware output (reasoning, call, opaque, ...)   |
//! | `ack:...`                 | answers `ack:<messages>:<bytes of last text>`                   |
//! | `digest`                  | answers `digest:<messages>:<hex>`, see [`messages_digest`]      |
//! | `text:N`                  | answers with `N` bytes of text                                  |
//! | anything else             | answers `echo: <text>` (and echoes an inline attachment)        |
//!
//! Provider config keys: `slow_drop_ms` (the provider's destructor sleeps) and
//! `provenance` (the provider states an output provenance). Unknown keys are rejected.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures::Stream;
use querymt::chat::{
    ChatCall, ChatCapabilities, ChatFunctionCallItem, ChatInputPart, ChatMessage, ChatMessageItem,
    ChatMessagePart, ChatOpaqueItem, ChatOutput, ChatOutputItem, ChatOutputProvenance,
    ChatOutputStatus, ChatProvider, ChatReasoningItem, ChatReasoningPart, ChatRole, ChatStream,
    FinishReason, MediaPart, MediaSource, StreamChunk, ToolResultPart,
};
use querymt::completion::{CompletionProvider, CompletionRequest, CompletionResponse};
use querymt::embedding::EmbeddingProvider;
use querymt::error::LLMError;
use querymt::plugin::{Fut, LLMProviderFactory};
use querymt::stt::{SttRequest, SttResponse};
use querymt::tts::{TtsRequest, TtsResponse, VoiceConfig};
use querymt::{LLMProvider, Usage};
use serde::{Deserialize, Serialize};

#[cfg(feature = "bench-support")]
pub mod bench_support;

/// Compiler that built this library (`rustc -V`).
pub const FIXTURE_RUSTC: &str = env!("FIXTURE_RUSTC");
/// Optimization level this library was built with (`OPT_LEVEL`).
pub const FIXTURE_OPT_LEVEL: &str = env!("FIXTURE_OPT_LEVEL");
/// Whether this library was built with randomized type layout: through `RUSTFLAGS`
/// (seen by the build script) or through `scripts/rustc-randomize-layout.sh` (the cfg).
pub const FIXTURE_RANDOMIZED_LAYOUT: bool =
    cfg!(qmt_randomized_layout) || matches!(env!("FIXTURE_RANDOMIZED_LAYOUT").as_bytes(), b"true");

/// Name the factory reports.
pub const FACTORY_NAME: &str = "fixture";

static INIT_CALLS: AtomicU64 = AtomicU64::new(0);
static CALLS_IN_FLIGHT: AtomicU64 = AtomicU64::new(0);
static CHUNKS_PRODUCED: AtomicU64 = AtomicU64::new(0);
static CANCELLATIONS: AtomicU64 = AtomicU64::new(0);
static PROVIDERS_RELEASED: AtomicU64 = AtomicU64::new(0);
static FACTORIES_RELEASED: AtomicU64 = AtomicU64::new(0);

/// Counters of one fixture library, returned by the `stats` command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stats {
    /// Times the factory was created in this library: once at `init`, and again for each
    /// factory call after the host released the previous factory.
    pub init_calls: u64,
    /// Calls and streams that have started and not ended.
    pub calls_in_flight: u64,
    /// Stream chunks the provider produced.
    pub chunks_produced: u64,
    /// Calls and streams dropped before they completed.
    pub cancellations: u64,
    /// Providers whose destructor ran.
    pub providers_released: u64,
    /// Factories whose destructor ran.
    #[serde(default)]
    pub factories_released: u64,
    /// Worker threads of the runtime the call ran on (0 outside a runtime).
    pub worker_threads: usize,
    /// `rustc -V` of the compiler that built this library.
    pub rustc: String,
    /// Optimization level of this library.
    pub opt_level: String,
    /// Whether this library was built with randomized type layout.
    pub randomized_layout: bool,
}

impl Stats {
    /// Reads the counters of this library.
    #[must_use]
    pub fn current() -> Self {
        Self {
            init_calls: INIT_CALLS.load(Ordering::SeqCst),
            calls_in_flight: CALLS_IN_FLIGHT.load(Ordering::SeqCst),
            chunks_produced: CHUNKS_PRODUCED.load(Ordering::SeqCst),
            cancellations: CANCELLATIONS.load(Ordering::SeqCst),
            providers_released: PROVIDERS_RELEASED.load(Ordering::SeqCst),
            factories_released: FACTORIES_RELEASED.load(Ordering::SeqCst),
            worker_threads: tokio::runtime::Handle::try_current()
                .map_or(0, |handle| handle.metrics().num_workers()),
            rustc: FIXTURE_RUSTC.to_string(),
            opt_level: FIXTURE_OPT_LEVEL.to_string(),
            randomized_layout: FIXTURE_RANDOMIZED_LAYOUT,
        }
    }
}

/// Counts a call in flight; counts a cancellation when dropped before [`CallGuard::complete`].
struct CallGuard {
    completed: bool,
}

impl CallGuard {
    fn new() -> Self {
        CALLS_IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
        Self { completed: false }
    }

    fn complete(&mut self) {
        self.completed = true;
    }
}

impl Drop for CallGuard {
    fn drop(&mut self) {
        CALLS_IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
        if !self.completed {
            CANCELLATIONS.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// A fast positional 64-bit checksum, used where the fixture reports the bytes it received.
#[must_use]
pub fn checksum(bytes: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut hash = 0xCBF2_9CE4_8422_2325_u64 ^ bytes.len() as u64;
    let (words, remainder) = bytes.as_chunks::<8>();
    for word in words {
        hash = (hash ^ u64::from_le_bytes(*word))
            .wrapping_mul(K)
            .rotate_left(29);
    }
    for byte in remainder {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(K);
    }
    hash
}

/// Digest of everything a chat request carries that matters for "received unchanged":
/// roles, texts, inline attachment bytes and function calls of every message.
#[must_use]
pub fn messages_digest(messages: &[ChatMessage]) -> u64 {
    let mut hash = 0u64;
    for message in messages {
        let mut buffer = format!("{:?}|{}|", message.role, message.text()).into_bytes();
        for part in message.input().unwrap_or_default() {
            match part {
                ChatInputPart::Attachment(media) => {
                    if let MediaSource::Inline { data } = media.source() {
                        buffer.extend_from_slice(data);
                    }
                }
                ChatInputPart::ToolResult(result) => {
                    buffer.extend_from_slice(result.call_id.as_bytes());
                    buffer.extend_from_slice(result.text_content().as_bytes());
                }
                ChatInputPart::Text { .. } | ChatInputPart::ToolChange(_) => {}
            }
        }
        for call in message.function_calls() {
            buffer.extend_from_slice(call.call_id.as_bytes());
            buffer.extend_from_slice(call.name.as_bytes());
            buffer.extend_from_slice(call.arguments.as_bytes());
        }
        hash = hash.rotate_left(7) ^ checksum(&buffer);
    }
    hash
}

/// Provider config accepted by the fixture.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct FixtureConfig {
    /// The provider's destructor sleeps this long.
    slow_drop_ms: u64,
    /// The provider states an output provenance.
    provenance: bool,
}

fn fixture_provenance() -> ChatOutputProvenance {
    ChatOutputProvenance {
        provider: FACTORY_NAME.into(),
        protocol: "fixture-protocol".into(),
        model: "fixture-model".into(),
        endpoint: "fixture://local".into(),
    }
}

/// The fixture's factory.
pub struct FixtureFactory;

impl FixtureFactory {
    /// Creates the factory and counts the creation (one per library `init`).
    #[must_use]
    pub fn new() -> Self {
        INIT_CALLS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for FixtureFactory {
    fn drop(&mut self) {
        FACTORIES_RELEASED.fetch_add(1, Ordering::SeqCst);
    }
}

impl Default for FixtureFactory {
    fn default() -> Self {
        Self::new()
    }
}

/// The factory for the in-process path, the same one the plugin exports.
#[must_use]
pub fn create_factory() -> Arc<dyn LLMProviderFactory> {
    Arc::new(FixtureFactory::new())
}

impl LLMProviderFactory for FixtureFactory {
    fn name(&self) -> &str {
        FACTORY_NAME
    }

    fn config_schema(&self) -> String {
        serde_json::json!({
            "type": "object",
            "properties": {
                "slow_drop_ms": {"type": "integer"},
                "provenance": {"type": "boolean"}
            },
            "additionalProperties": false
        })
        .to_string()
    }

    fn from_config(&self, cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        let cfg: FixtureConfig = if cfg.trim().is_empty() {
            FixtureConfig::default()
        } else {
            serde_json::from_str(cfg)
                .map_err(|err| LLMError::InvalidRequest(format!("invalid fixture config: {err}")))?
        };
        Ok(Box::new(FixtureProvider {
            slow_drop_ms: cfg.slow_drop_ms,
            provenance: cfg.provenance.then(fixture_provenance),
        }))
    }

    fn list_models<'a>(&'a self, _cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        Box::pin(async {
            Ok(vec![
                "fixture-model".to_string(),
                "fixture-large".to_string(),
            ])
        })
    }

    fn supports_custom_models(&self) -> bool {
        true
    }
}

/// The fixture's provider.
pub struct FixtureProvider {
    slow_drop_ms: u64,
    provenance: Option<ChatOutputProvenance>,
}

impl Drop for FixtureProvider {
    fn drop(&mut self) {
        if self.slow_drop_ms > 0 {
            std::thread::sleep(Duration::from_millis(self.slow_drop_ms));
        }
        PROVIDERS_RELEASED.fetch_add(1, Ordering::SeqCst);
    }
}

/// What a chat request asks the fixture to do.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Stream { total: u64, bytes: usize },
    Panic,
    PanicAfter(u64),
    Sleep(u64),
    Spawn,
    RateLimited(u64),
    Log { level: log::Level, target: String },
    Stats,
    Structured(String),
    Ack,
    Digest,
    Text(usize),
    Echo(String),
}

fn parse_command(text: &str) -> Command {
    let mut parts = text.splitn(3, ':');
    let head = parts.next().unwrap_or_default();
    let first = parts.next();
    let second = parts.next();
    let number = |value: Option<&str>| value.and_then(|v| v.trim().parse::<u64>().ok());
    match head {
        "stream" => match number(first) {
            Some(total) => Command::Stream {
                total,
                bytes: number(second).map_or(16, |n| n as usize),
            },
            None => Command::Echo(text.to_string()),
        },
        "panic" if first.is_none() => Command::Panic,
        "panic_after" => {
            number(first).map_or_else(|| Command::Echo(text.to_string()), Command::PanicAfter)
        }
        "sleep" => number(first).map_or_else(|| Command::Echo(text.to_string()), Command::Sleep),
        "spawn" if first.is_none() => Command::Spawn,
        "rate_limited" => {
            number(first).map_or_else(|| Command::Echo(text.to_string()), Command::RateLimited)
        }
        "log" => match first.and_then(|level| level.parse::<log::Level>().ok()) {
            Some(level) => Command::Log {
                level,
                target: second.unwrap_or("fixture").to_string(),
            },
            None => Command::Echo(text.to_string()),
        },
        "stats" if first.is_none() => Command::Stats,
        "structured" => Command::Structured(
            text.strip_prefix("structured:")
                .unwrap_or_default()
                .to_string(),
        ),
        "ack" => Command::Ack,
        "digest" if first.is_none() => Command::Digest,
        "text" => number(first).map_or_else(
            || Command::Echo(text.to_string()),
            |n| Command::Text(n as usize),
        ),
        _ => Command::Echo(text.to_string()),
    }
}

fn last_text(call: &ChatCall<'_>) -> String {
    call.messages
        .last()
        .map(ChatMessage::text)
        .unwrap_or_default()
}

fn text_output(text: String) -> ChatOutput {
    ChatOutput::from_projections(None, Some(text), None, None, Some(FinishReason::Stop))
}

/// The bytes of the first inline attachment of the last message.
fn inline_attachment(call: &ChatCall<'_>) -> Option<MediaPart> {
    let last = call.messages.last()?;
    last.input()?.iter().find_map(|part| match part {
        ChatInputPart::Attachment(media)
            if matches!(media.source(), MediaSource::Inline { .. }) =>
        {
            Some((**media).clone())
        }
        _ => None,
    })
}

fn structured_output(text: &str, provenance: Option<ChatOutputProvenance>) -> ChatOutput {
    let mut message_ext = serde_json::Map::new();
    message_ext.insert("fixture_ext".into(), serde_json::json!("message"));
    let mut call_ext = serde_json::Map::new();
    call_ext.insert("fixture_sig".into(), serde_json::json!("sig-1"));
    ChatOutput {
        response_id: Some("fixture-response".into()),
        items: vec![
            ChatOutputItem::Reasoning(ChatReasoningItem {
                id: Some("rs-1".into()),
                summary: vec![ChatReasoningPart {
                    text: "considering the request".into(),
                    extensions: serde_json::Map::new(),
                }],
                content: Vec::new(),
                encrypted_content: Some("encrypted-state".into()),
                signature: Some("reasoning-signature".into()),
                status: Some(ChatOutputStatus::Completed),
                extensions: serde_json::Map::new(),
            }),
            ChatOutputItem::Message(ChatMessageItem {
                id: Some("msg-1".into()),
                role: ChatRole::Assistant,
                phase: Some("final_answer".into()),
                status: Some(ChatOutputStatus::Completed),
                parts: vec![ChatMessagePart::Text {
                    text: format!("structured: {text}"),
                    annotations: Vec::new(),
                    extensions: serde_json::Map::new(),
                }],
                extensions: message_ext,
            }),
            ChatOutputItem::FunctionCall(ChatFunctionCallItem {
                item_id: Some("fc-1".into()),
                call_id: "call-1".into(),
                name: "lookup".into(),
                // Raw argument text is preserved exactly, including its spacing.
                arguments: "{\"q\":  \"fixture\" ,\"n\":1}".into(),
                status: Some(ChatOutputStatus::Completed),
                extensions: call_ext,
            }),
            ChatOutputItem::Opaque(ChatOpaqueItem {
                original_type: "fixture_opaque".into(),
                payload: serde_json::json!({"k": 1}),
            }),
        ],
        status: Some(ChatOutputStatus::Completed),
        usage: Some(Usage {
            input_tokens: 10,
            output_tokens: 20,
            ..Usage::default()
        }),
        finish_reason: Some(FinishReason::ToolCalls),
        provenance: provenance.or_else(|| Some(fixture_provenance())),
        extensions: serde_json::Map::new(),
    }
}

fn pattern_text(len: usize) -> String {
    (0..len)
        .map(|i| char::from(b'a' + (i % 26) as u8))
        .collect()
}

fn chunk_text(index: u64, bytes: usize) -> String {
    format!("{index:0>bytes$}")
}

/// Stream of the fixture: produces its chunks synchronously, counting each one.
struct FixtureStream {
    guard: CallGuard,
    plan: Plan,
}

enum Plan {
    Counted {
        index: u64,
        total: u64,
        bytes: usize,
        panic_after: Option<u64>,
    },
    Fixed(VecDeque<StreamChunk>),
}

impl Stream for FixtureStream {
    type Item = Result<StreamChunk, LLMError>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match &mut this.plan {
            Plan::Counted {
                index,
                total,
                bytes,
                panic_after,
            } => {
                if *index < *total {
                    if *panic_after == Some(*index) {
                        panic!("boom after {index} chunks");
                    }
                    CHUNKS_PRODUCED.fetch_add(1, Ordering::Relaxed);
                    let chunk = StreamChunk::Text(chunk_text(*index, *bytes));
                    *index += 1;
                    Poll::Ready(Some(Ok(chunk)))
                } else if *index == *total {
                    *index += 1;
                    this.guard.complete();
                    Poll::Ready(Some(Ok(StreamChunk::Done {
                        finish_reason: FinishReason::Stop,
                    })))
                } else {
                    Poll::Ready(None)
                }
            }
            Plan::Fixed(chunks) => match chunks.pop_front() {
                Some(chunk) => {
                    CHUNKS_PRODUCED.fetch_add(1, Ordering::Relaxed);
                    if chunks.is_empty() {
                        this.guard.complete();
                    }
                    Poll::Ready(Some(Ok(chunk)))
                }
                None => Poll::Ready(None),
            },
        }
    }
}

impl FixtureProvider {
    async fn run_chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        let text = last_text(call);
        let command = parse_command(&text);
        if command == Command::Stats {
            let stats = serde_json::to_string(&Stats::current())
                .map_err(|err| LLMError::GenericError(err.to_string()))?;
            return Ok(text_output(stats));
        }
        let mut guard = CallGuard::new();
        let output = match command {
            Command::Panic => panic!("boom"),
            Command::Sleep(ms) => {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                text_output(format!("slept:{ms}"))
            }
            Command::Spawn => {
                let value = tokio::spawn(async { 41 + 1 })
                    .await
                    .map_err(|err| LLMError::PluginError(format!("spawned task failed: {err}")))?;
                text_output(format!("spawned:{value}"))
            }
            Command::RateLimited(secs) => {
                return Err(LLMError::RateLimited {
                    message: "fixture rate limit".into(),
                    retry_after_secs: Some(secs),
                });
            }
            Command::Log { level, target } => {
                log::log!(target: &target, level, "fixture log at {level}");
                text_output("logged".into())
            }
            Command::Structured(echo) => structured_output(&echo, self.provenance.clone()),
            Command::Ack => {
                let last_len = call.messages.last().map_or(0, |m| m.text().len());
                text_output(format!("ack:{}:{last_len}", call.messages.len()))
            }
            Command::Digest => text_output(format!(
                "digest:{}:{:016x}",
                call.messages.len(),
                messages_digest(call.messages)
            )),
            Command::Text(len) => text_output(pattern_text(len)),
            Command::Echo(text) => {
                let mut output = text_output(format!("echo: {text}"));
                if let Some(media) = inline_attachment(call)
                    && let Some(ChatOutputItem::Message(message)) = output.items.first_mut()
                {
                    message.parts.push(ChatMessagePart::Media(Box::new(media)));
                }
                output
            }
            Command::Stream { .. } | Command::PanicAfter(_) | Command::Stats => {
                text_output(format!("echo: {text}"))
            }
        };
        guard.complete();
        Ok(output)
    }
}

#[async_trait]
impl ChatProvider for FixtureProvider {
    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        self.run_chat(call).await
    }

    async fn chat_stream(&self, call: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
        let text = last_text(call);
        let plan = match parse_command(&text) {
            Command::Stream { total, bytes } => Plan::Counted {
                index: 0,
                total,
                bytes,
                panic_after: None,
            },
            Command::PanicAfter(after) => Plan::Counted {
                index: 0,
                total: after.saturating_add(1),
                bytes: 16,
                panic_after: Some(after),
            },
            Command::Panic => panic!("boom"),
            Command::RateLimited(secs) => {
                return Err(LLMError::RateLimited {
                    message: "fixture rate limit".into(),
                    retry_after_secs: Some(secs),
                });
            }
            Command::Sleep(ms) => {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                single_chunk_plan(format!("slept:{ms}"))
            }
            Command::Log { level, target } => {
                log::log!(target: &target, level, "fixture log at {level}");
                single_chunk_plan("logged".into())
            }
            other => {
                let output = match other {
                    Command::Echo(text) => format!("echo: {text}"),
                    _ => format!("echo: {text}"),
                };
                single_chunk_plan(output)
            }
        };
        Ok(Box::pin(FixtureStream {
            guard: CallGuard::new(),
            plan,
        }))
    }

    fn capabilities(&self) -> ChatCapabilities {
        ChatCapabilities::NONE.with_streaming(true)
    }

    fn output_provenance(&self) -> Option<ChatOutputProvenance> {
        self.provenance.clone()
    }
}

fn single_chunk_plan(text: String) -> Plan {
    Plan::Fixed(VecDeque::from([
        StreamChunk::Text(text),
        StreamChunk::Done {
            finish_reason: FinishReason::Stop,
        },
    ]))
}

#[async_trait]
impl CompletionProvider for FixtureProvider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
        Ok(CompletionResponse {
            text: format!("completed: {}", req.prompt),
        })
    }
}

#[async_trait]
impl EmbeddingProvider for FixtureProvider {
    async fn embed(&self, _input: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        Err(LLMError::NotImplemented(
            "the fixture does not implement embeddings".into(),
        ))
    }
}

#[async_trait]
impl LLMProvider for FixtureProvider {
    async fn call_tool(
        &self,
        name: &str,
        args: serde_json::Value,
    ) -> Result<Vec<ToolResultPart>, LLMError> {
        Ok(vec![ToolResultPart::text(format!("{name}:{args}"))])
    }

    /// Reports `<len>:<checksum>` of the audio it received.
    async fn transcribe(&self, req: &SttRequest) -> Result<SttResponse, LLMError> {
        Ok(SttResponse {
            text: format!("{}:{:016x}", req.audio.len(), checksum(&req.audio)),
        })
    }

    /// Echoes the reference audio of a cloned voice. Otherwise `audio:N` yields `N`
    /// patterned bytes and any other text yields its own bytes.
    async fn speech(&self, req: &TtsRequest) -> Result<TtsResponse, LLMError> {
        let audio = match (&req.voice_config, req.text.strip_prefix("audio:")) {
            (
                Some(VoiceConfig::Clone {
                    reference_audio, ..
                }),
                _,
            ) => reference_audio.clone(),
            (_, Some(len)) => {
                let len: usize = len.trim().parse().map_err(|_| {
                    LLMError::InvalidRequest(format!("invalid audio length `{len}`"))
                })?;
                (0..len).map(|i| (i % 251) as u8).collect()
            }
            _ => req.text.clone().into_bytes(),
        };
        Ok(TtsResponse {
            audio,
            mime_type: Some("audio/wav".into()),
        })
    }
}

querymt::export_native_plugin!(FixtureFactory::new());
