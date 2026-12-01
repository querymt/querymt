//! Case table, payload builders, the three measurement paths and report rendering of the
//! native interface benchmark (`benches/native_abi.rs`, `examples/native_abi_report.rs`).
//!
//! Every case outside the `codec` group runs on three paths that use the same provider
//! implementation and the same payloads:
//!
//! - `in_process`: the fixture provider, called directly;
//! - `codec_only`: the same provider behind [`CodecOnlyProvider`], which encodes and decodes
//!   every request, result and chunk with the `native_abi` helpers (no thread hop, no FFI call);
//! - `native`: the plugin library loaded through the native interface.
//!
//! `codec_only` minus `in_process` is the serialization cost; `native` minus `codec_only` is the
//! cost of the channel.

use std::future::Future;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use async_trait::async_trait;
use futures::StreamExt;
use querymt::LLMProvider;
use querymt::chat::{
    ChatCall, ChatCapabilities, ChatMessage, ChatOutput, ChatOutputProvenance, ChatProvider,
    ChatStream, StreamChunk, Tool, ToolResultPart,
};
use querymt::completion::{CompletionProvider, CompletionRequest, CompletionResponse};
use querymt::embedding::EmbeddingProvider;
use querymt::error::LLMError;
use querymt::plugin::native_abi::{
    self, CallToolRequest, ChatRequestOwned, ChatRequestRef, OpenResult, StreamItem,
};
use querymt::plugin::{Fut, LLMProviderFactory};
use querymt::stt::{SttRequest, SttResponse};
use querymt::tts::{TtsRequest, TtsResponse};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{checksum, create_factory};

// ---- paths -----------------------------------------------------------------------------------

/// One of the three measurement paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BenchPath {
    /// The provider linked into the benchmark and called directly.
    InProcess,
    /// The linked provider with every payload encoded and decoded as the native interface does.
    CodecOnly,
    /// The plugin library loaded through the native interface.
    Native,
}

impl BenchPath {
    /// All paths, in report order.
    pub const ALL: [BenchPath; 3] = [
        BenchPath::InProcess,
        BenchPath::CodecOnly,
        BenchPath::Native,
    ];

    /// The name used in benchmark IDs.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            BenchPath::InProcess => "in_process",
            BenchPath::CodecOnly => "codec_only",
            BenchPath::Native => "native",
        }
    }
}

/// A factory and an opened provider on one path.
pub struct Target {
    /// The path this target measures.
    pub path: BenchPath,
    /// The factory of the path.
    pub factory: Arc<dyn LLMProviderFactory>,
    /// A provider opened from the factory with an empty config.
    pub provider: Arc<dyn LLMProvider>,
}

impl Target {
    /// Opens a provider on `factory`.
    ///
    /// # Errors
    ///
    /// Returns the factory's error when it rejects the empty config.
    pub fn new(path: BenchPath, factory: Arc<dyn LLMProviderFactory>) -> Result<Self, LLMError> {
        let provider: Arc<dyn LLMProvider> = Arc::from(factory.from_config("{}")?);
        Ok(Self {
            path,
            factory,
            provider,
        })
    }

    /// The `in_process` target.
    ///
    /// # Errors
    ///
    /// Returns the factory's error when it cannot open a provider.
    pub fn in_process() -> Result<Self, LLMError> {
        Self::new(BenchPath::InProcess, create_factory())
    }

    /// The `codec_only` target.
    ///
    /// # Errors
    ///
    /// Returns the factory's error when it cannot open a provider.
    pub fn codec_only() -> Result<Self, LLMError> {
        Self::new(
            BenchPath::CodecOnly,
            Arc::new(CodecOnlyFactory {
                inner: create_factory(),
            }),
        )
    }
}

// ---- codec-only path ---------------------------------------------------------------------------

/// Encodes into `buf` and decodes the bytes again: what one native crossing costs in codec work.
fn roundtrip<T: Serialize + DeserializeOwned>(buf: &mut Vec<u8>, value: &T) -> Result<T, LLMError> {
    native_abi::encode_into(buf, value)?;
    Ok(native_abi::decode(buf)?)
}

/// Factory wrapper of the `codec_only` path.
pub struct CodecOnlyFactory {
    inner: Arc<dyn LLMProviderFactory>,
}

impl LLMProviderFactory for CodecOnlyFactory {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn config_schema(&self) -> String {
        self.inner.config_schema()
    }

    fn from_config(&self, cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        let mut buf = Vec::new();
        let cfg: String = roundtrip(&mut buf, &cfg.to_string())?;
        let inner: Arc<dyn LLMProvider> = Arc::from(self.inner.from_config(&cfg)?);
        let open = OpenResult {
            provider: 1,
            capabilities: inner.capabilities(),
            tools: inner.tools().map(<[Tool]>::to_vec),
            tool_servers: std::collections::BTreeMap::new(),
            output_provenance: inner.output_provenance(),
        };
        let open: OpenResult = roundtrip(&mut buf, &open)?;
        Ok(Box::new(CodecOnlyProvider {
            inner,
            capabilities: open.capabilities,
            tools: open.tools,
            provenance: open.output_provenance,
        }))
    }

    fn list_models<'a>(&'a self, cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        let cfg = cfg.to_string();
        Box::pin(async move {
            let mut buf = Vec::new();
            let cfg: String = roundtrip(&mut buf, &cfg)?;
            let models = self.inner.list_models(&cfg).await?;
            roundtrip(&mut buf, &models)
        })
    }

    fn supports_custom_models(&self) -> bool {
        self.inner.supports_custom_models()
    }
}

/// Wraps a provider and encodes and decodes every request, result and chunk with the
/// `native_abi` helpers. It adds no thread hop and no FFI call.
pub struct CodecOnlyProvider {
    inner: Arc<dyn LLMProvider>,
    capabilities: ChatCapabilities,
    tools: Option<Vec<Tool>>,
    provenance: Option<ChatOutputProvenance>,
}

impl CodecOnlyProvider {
    fn decode_chat_request(
        call: &ChatCall<'_>,
        buf: &mut Vec<u8>,
    ) -> Result<ChatRequestOwned, LLMError> {
        native_abi::encode_into(
            buf,
            &ChatRequestRef {
                messages: call.messages,
                tools: call.tools,
                options: &call.options,
            },
        )?;
        Ok(native_abi::decode(buf)?)
    }
}

#[async_trait]
impl ChatProvider for CodecOnlyProvider {
    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        let mut buf = Vec::new();
        let req = Self::decode_chat_request(call, &mut buf)?;
        let call = ChatCall::new(&req.messages)
            .maybe_tools(req.tools.as_deref())
            .options(req.options);
        let output = self.inner.chat(&call).await?;
        roundtrip(&mut buf, &output)
    }

    async fn chat_stream(&self, call: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
        let mut buf = Vec::new();
        let req = Self::decode_chat_request(call, &mut buf)?;
        let call = ChatCall::new(&req.messages)
            .maybe_tools(req.tools.as_deref())
            .options(req.options);
        let stream = self.inner.chat_stream(&call).await?;
        let mut chunk_buf = Vec::new();
        Ok(Box::pin(stream.map(move |item| {
            let item: StreamItem = item.map_err(|err| err.to_payload());
            let item: StreamItem = roundtrip(&mut chunk_buf, &item)?;
            item.map_err(LLMError::from_payload)
        })))
    }

    fn capabilities(&self) -> ChatCapabilities {
        self.capabilities
    }

    fn output_provenance(&self) -> Option<ChatOutputProvenance> {
        self.provenance.clone()
    }
}

#[async_trait]
impl CompletionProvider for CodecOnlyProvider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
        let mut buf = Vec::new();
        let req: CompletionRequest = roundtrip(&mut buf, req)?;
        let response = self.inner.complete(&req).await?;
        roundtrip(&mut buf, &response)
    }
}

#[async_trait]
impl EmbeddingProvider for CodecOnlyProvider {
    async fn embed(&self, input: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        let mut buf = Vec::new();
        let input: Vec<String> = roundtrip(&mut buf, &input)?;
        let vectors = self.inner.embed(input).await?;
        roundtrip(&mut buf, &vectors)
    }
}

#[async_trait]
impl LLMProvider for CodecOnlyProvider {
    fn tools(&self) -> Option<&[Tool]> {
        self.tools.as_deref()
    }

    async fn call_tool(
        &self,
        name: &str,
        args: serde_json::Value,
    ) -> Result<Vec<ToolResultPart>, LLMError> {
        let mut buf = Vec::new();
        let req = CallToolRequest {
            name: name.to_string(),
            args,
        };
        native_abi::encode_into(&mut buf, &req)?;
        let req: CallToolRequest = native_abi::decode(&buf)?;
        let parts = self.inner.call_tool(&req.name, req.args).await?;
        roundtrip(&mut buf, &parts)
    }

    async fn transcribe(&self, req: &SttRequest) -> Result<SttResponse, LLMError> {
        let mut buf = Vec::new();
        let req: SttRequest = roundtrip(&mut buf, req)?;
        let response = self.inner.transcribe(&req).await?;
        roundtrip(&mut buf, &response)
    }

    async fn speech(&self, req: &TtsRequest) -> Result<TtsResponse, LLMError> {
        let mut buf = Vec::new();
        let req: TtsRequest = roundtrip(&mut buf, req)?;
        let response = self.inner.speech(&req).await?;
        roundtrip(&mut buf, &response)
    }
}

// ---- cases ---------------------------------------------------------------------------------------

/// What one case does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Workload {
    /// Non-streaming chat with a short request and result.
    ChatSmall,
    /// Streamed chat, timed until its first chunk.
    StreamFirstChunk,
    /// A call to an operation the provider does not implement.
    NotImplemented,
    /// Create a provider from a config and drop it.
    OpenClose,
    /// Chat round trip with a request of `messages` messages.
    History {
        /// Number of messages in the request.
        messages: usize,
    },
    /// Time on the calling thread before a chat call first yields.
    CallReturn {
        /// Number of messages in the request.
        messages: usize,
    },
    /// One streamed chat of `chunks` text chunks of `bytes` bytes.
    Stream {
        /// Number of chunks.
        chunks: u64,
        /// Bytes per chunk.
        bytes: usize,
    },
    /// `streams` streamed chats of `chunks` chunks at the same time.
    ConcurrentStreams {
        /// Number of concurrent streams.
        streams: usize,
        /// Chunks per stream.
        chunks: u64,
    },
    /// `calls` small chat calls at the same time.
    ConcurrentCalls {
        /// Number of concurrent calls.
        calls: usize,
    },
    /// Chat request text of `bytes` bytes, short result.
    RequestText {
        /// Payload size.
        bytes: usize,
    },
    /// Short chat request, result text of `bytes` bytes.
    ResponseText {
        /// Payload size.
        bytes: usize,
    },
    /// Transcription audio of `bytes` bytes sent to the provider.
    RequestBinary {
        /// Payload size.
        bytes: usize,
    },
    /// Speech audio of `bytes` bytes returned to the host.
    ResponseBinary {
        /// Payload size.
        bytes: usize,
    },
}

/// What a case counts for its throughput line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseThroughput {
    /// Chunks or calls per iteration.
    Elements(u64),
    /// Bytes per iteration.
    Bytes(u64),
}

/// One benchmark case outside the `codec` group.
#[derive(Debug, Clone)]
pub struct Case {
    /// Group name.
    pub group: &'static str,
    /// Case name within the group.
    pub name: String,
    /// What it does.
    pub workload: Workload,
}

impl Case {
    fn new(group: &'static str, name: impl Into<String>, workload: Workload) -> Self {
        Self {
            group,
            name: name.into(),
            workload,
        }
    }

    /// The benchmark ID of this case on `path`: `<group>/<path>/<case>`.
    #[must_use]
    pub fn id(&self, path: BenchPath) -> String {
        format!("{}/{}/{}", self.group, path.name(), self.name)
    }

    /// The case without its path: `<group>/<case>`.
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}/{}", self.group, self.name)
    }

    /// What the benchmark counts as throughput; `None` for pure latency cases.
    #[must_use]
    pub fn throughput(&self) -> Option<CaseThroughput> {
        match self.workload {
            Workload::History { messages } => Some(CaseThroughput::Bytes(encoded_request_len(
                &history(messages),
            ) as u64)),
            Workload::Stream { chunks, .. } => Some(CaseThroughput::Elements(chunks)),
            Workload::ConcurrentStreams { streams, chunks } => {
                Some(CaseThroughput::Elements(streams as u64 * chunks))
            }
            Workload::ConcurrentCalls { calls } => Some(CaseThroughput::Elements(calls as u64)),
            Workload::RequestText { bytes }
            | Workload::ResponseText { bytes }
            | Workload::RequestBinary { bytes }
            | Workload::ResponseBinary { bytes } => Some(CaseThroughput::Bytes(bytes as u64)),
            Workload::ChatSmall
            | Workload::StreamFirstChunk
            | Workload::NotImplemented
            | Workload::OpenClose
            | Workload::CallReturn { .. } => None,
        }
    }

    /// Whether the case needs a smaller sample size and a longer measurement time.
    #[must_use]
    pub fn is_large(&self) -> bool {
        matches!(
            self.workload,
            Workload::RequestText { bytes }
                | Workload::ResponseText { bytes }
                | Workload::RequestBinary { bytes }
                | Workload::ResponseBinary { bytes } if bytes >= 16 << 20
        ) || matches!(
            self.workload,
            Workload::Stream {
                chunks: 100_000,
                ..
            } | Workload::ConcurrentStreams { streams: 16, .. }
        )
    }
}

/// Sizes of the `bandwidth` group: `(label, bytes)`.
pub const BANDWIDTH_SIZES: [(&str, usize); 4] = [
    ("1KiB", 1 << 10),
    ("64KiB", 64 << 10),
    ("1MiB", 1 << 20),
    ("16MiB", 16 << 20),
];

/// Every case outside the `codec` group, in group order.
#[must_use]
pub fn cases() -> Vec<Case> {
    let mut cases = vec![
        Case::new("latency", "chat_small", Workload::ChatSmall),
        Case::new("latency", "stream_first_chunk", Workload::StreamFirstChunk),
        Case::new("latency", "not_implemented", Workload::NotImplemented),
        Case::new("latency", "open_close", Workload::OpenClose),
    ];
    for messages in [10, 100, 1000] {
        cases.push(Case::new(
            "history",
            format!("messages_{messages}"),
            Workload::History { messages },
        ));
    }
    for messages in [10, 100, 1000] {
        cases.push(Case::new(
            "call_return",
            format!("history_{messages}"),
            Workload::CallReturn { messages },
        ));
    }
    for (name, chunks, bytes) in [
        ("chunks_100", 100, 16),
        ("chunks_10000", 10_000, 16),
        ("chunks_100000", 100_000, 16),
        ("chunks_10000_1KiB", 10_000, 1024),
    ] {
        cases.push(Case::new(
            "stream",
            name,
            Workload::Stream { chunks, bytes },
        ));
    }
    for streams in [1, 4, 16] {
        cases.push(Case::new(
            "concurrent_stream",
            format!("streams_{streams}"),
            Workload::ConcurrentStreams {
                streams,
                chunks: 10_000,
            },
        ));
    }
    for calls in [1, 8, 64] {
        cases.push(Case::new(
            "concurrent_calls",
            format!("calls_{calls}"),
            Workload::ConcurrentCalls { calls },
        ));
    }
    for (direction, make) in [
        (
            "request_text",
            (|bytes| Workload::RequestText { bytes }) as fn(usize) -> Workload,
        ),
        ("response_text", |bytes| Workload::ResponseText { bytes }),
        ("request_binary", |bytes| Workload::RequestBinary { bytes }),
        ("response_binary", |bytes| Workload::ResponseBinary {
            bytes,
        }),
    ] {
        for (label, bytes) in BANDWIDTH_SIZES {
            cases.push(Case::new(
                "bandwidth",
                format!("{direction}_{label}"),
                make(bytes),
            ));
        }
    }
    cases
}

/// The benchmark IDs of every case outside `codec`, on every path.
#[must_use]
pub fn case_ids() -> Vec<String> {
    cases()
        .iter()
        .flat_map(|case| BenchPath::ALL.map(|path| case.id(path)))
        .collect()
}

// ---- payload builders ------------------------------------------------------------------------------

/// A one-message request carrying `text`.
#[must_use]
pub fn text_request(text: impl Into<String>) -> Vec<ChatMessage> {
    vec![ChatMessage::user().text(text).build()]
}

/// A conversation of `messages` messages with text, tool calls and tool results, ending in a
/// user message that makes the fixture answer with a short `ack:`.
#[must_use]
pub fn history(messages: usize) -> Vec<ChatMessage> {
    let mut out = Vec::with_capacity(messages);
    for i in 0..messages.saturating_sub(1) {
        let message = match i % 3 {
            0 => ChatMessage::user()
                .text(format!("question {i}: what is the status of build {i}?"))
                .build(),
            1 => ChatMessage::assistant()
                .text(format!("checking build {i}"))
                .tool_use(
                    format!("call-{i}"),
                    "build_status",
                    serde_json::json!({"build": i}),
                )
                .build(),
            _ => ChatMessage::user()
                .tool_result(
                    format!("call-{}", i - 1),
                    Some("build_status".into()),
                    false,
                    vec![ToolResultPart::text(format!("build {i} passed in 42s"))],
                )
                .build(),
        };
        out.push(message);
    }
    out.push(ChatMessage::user().text("ack:history").build());
    out
}

/// Size in bytes of `messages` encoded as a native chat request.
#[must_use]
pub fn encoded_request_len(messages: &[ChatMessage]) -> usize {
    let options = querymt::chat::GenerationOptions::NONE;
    native_abi::encode(&ChatRequestRef {
        messages,
        tools: None,
        options: &options,
    })
    .map_or(0, |bytes| bytes.len())
}

/// `bytes` bytes of deterministic audio.
#[must_use]
pub fn audio(bytes: usize) -> Vec<u8> {
    (0..bytes).map(|i| (i % 251) as u8).collect()
}

// ---- running a case ----------------------------------------------------------------------------------

/// What one run of a case produced, for the equality check between paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseRun {
    /// Canonical description of the results; equal on every path when the paths agree.
    pub digest: String,
    /// Chunks or results the host received.
    pub items: u64,
}

/// Polls `future` once with a no-op waker. Returns whether it is still pending.
pub fn poll_once_is_pending<F: Future>(future: &mut std::pin::Pin<&mut F>) -> bool {
    let mut cx = Context::from_waker(Waker::noop());
    matches!(future.as_mut().poll(&mut cx), Poll::Pending)
}

fn describe_output(output: &ChatOutput) -> String {
    format!(
        "{}|{:?}|{:?}",
        output.text().unwrap_or_default(),
        output.finish_reason,
        output.usage
    )
}

fn describe_bytes(bytes: &[u8], verify: bool) -> String {
    if verify {
        format!("{}:{:016x}", bytes.len(), checksum(bytes))
    } else {
        bytes.len().to_string()
    }
}

/// Request payloads of a workload, built once outside any timed region.
#[derive(Clone)]
pub enum Payload {
    /// The workload sends no payload of its own.
    None,
    /// A chat request.
    Messages(Arc<Vec<ChatMessage>>),
    /// A transcription request.
    Stt(Arc<SttRequest>),
    /// A speech request.
    Tts(Arc<TtsRequest>),
}

impl Workload {
    /// Builds the request payload of this workload.
    #[must_use]
    pub fn prepare(self) -> Payload {
        let messages = |text: String| Payload::Messages(Arc::new(text_request(text)));
        match self {
            Workload::ChatSmall | Workload::ConcurrentCalls { .. } => messages("ping".into()),
            Workload::StreamFirstChunk => messages("stream:100".into()),
            Workload::NotImplemented | Workload::OpenClose => Payload::None,
            Workload::History { messages } | Workload::CallReturn { messages } => {
                Payload::Messages(Arc::new(history(messages)))
            }
            Workload::Stream { chunks, bytes } => messages(format!("stream:{chunks}:{bytes}")),
            Workload::ConcurrentStreams { chunks, .. } => messages(format!("stream:{chunks}:16")),
            Workload::RequestText { bytes } => messages(format!("ack:{}", "x".repeat(bytes))),
            Workload::ResponseText { bytes } => messages(format!("text:{bytes}")),
            Workload::RequestBinary { bytes } => {
                Payload::Stt(Arc::new(SttRequest::default().audio(audio(bytes))))
            }
            Workload::ResponseBinary { bytes } => {
                Payload::Tts(Arc::new(TtsRequest::new().text(format!("audio:{bytes}"))))
            }
        }
    }
}

/// Consumes one stream. Returns the text chunks received and a digest.
async fn consume_stream(
    provider: &dyn LLMProvider,
    messages: &[ChatMessage],
    verify: bool,
) -> Result<(u64, u64), LLMError> {
    let call = ChatCall::new(messages);
    let mut stream = provider.chat_stream(&call).await?;
    let mut received = 0u64;
    let mut hash = 0u64;
    let mut terminal = false;
    while let Some(item) = stream.next().await {
        match item? {
            StreamChunk::Text(text) => {
                if verify {
                    hash = hash.rotate_left(5) ^ checksum(text.as_bytes());
                }
                received += 1;
            }
            StreamChunk::Done { .. } => terminal = true,
            _ => {}
        }
    }
    if !terminal {
        return Err(LLMError::PluginError("stream ended without Done".into()));
    }
    Ok((received, hash))
}

fn wrong_payload(workload: Workload) -> LLMError {
    LLMError::InvalidRequest(format!("payload does not match workload {workload:?}"))
}

/// Runs `workload` once on `target` with a payload from [`Workload::prepare`]. With `verify` the
/// digest covers the full results; without it only lengths and counts, so timed runs do not pay
/// for checksums.
///
/// # Errors
///
/// Returns the provider's error, or a plugin error when a result has the wrong shape.
pub async fn execute_prepared(
    workload: Workload,
    payload: &Payload,
    target: &Target,
    verify: bool,
) -> Result<CaseRun, LLMError> {
    let provider = &*target.provider;
    let messages = match payload {
        Payload::Messages(messages) => Some(messages),
        _ => None,
    };
    match workload {
        Workload::ChatSmall
        | Workload::History { .. }
        | Workload::CallReturn { .. }
        | Workload::RequestText { .. } => {
            let messages = messages.ok_or_else(|| wrong_payload(workload))?;
            let output = provider.chat(&ChatCall::new(messages)).await?;
            Ok(CaseRun {
                digest: describe_output(&output),
                items: 1,
            })
        }
        Workload::StreamFirstChunk => {
            let messages = messages.ok_or_else(|| wrong_payload(workload))?;
            let call = ChatCall::new(messages);
            let mut stream = provider.chat_stream(&call).await?;
            let first = stream
                .next()
                .await
                .ok_or_else(|| LLMError::PluginError("stream ended before a chunk".into()))??;
            let StreamChunk::Text(text) = first else {
                return Err(LLMError::PluginError("first chunk is not text".into()));
            };
            Ok(CaseRun {
                digest: text,
                items: 1,
            })
        }
        Workload::NotImplemented => match provider.embed(vec!["x".into()]).await {
            Err(LLMError::NotImplemented(_)) => Ok(CaseRun {
                digest: "not_implemented".into(),
                items: 1,
            }),
            other => Err(LLMError::PluginError(format!(
                "embed should be not implemented, got {other:?}"
            ))),
        },
        Workload::OpenClose => {
            let opened = target.factory.from_config("{}")?;
            drop(opened);
            Ok(CaseRun {
                digest: "opened".into(),
                items: 1,
            })
        }
        Workload::Stream { .. } => {
            let messages = messages.ok_or_else(|| wrong_payload(workload))?;
            let (received, hash) = consume_stream(provider, messages, verify).await?;
            Ok(CaseRun {
                digest: format!("{received}:{hash:016x}"),
                items: received,
            })
        }
        Workload::ConcurrentStreams { streams, .. } => {
            let messages = messages.ok_or_else(|| wrong_payload(workload))?;
            let mut tasks = Vec::with_capacity(streams);
            for _ in 0..streams {
                let provider = Arc::clone(&target.provider);
                let messages = Arc::clone(messages);
                tasks.push(tokio::spawn(async move {
                    consume_stream(&*provider, &messages, verify).await
                }));
            }
            let mut total = 0;
            let mut digests = Vec::new();
            for task in tasks {
                let (received, hash) = task
                    .await
                    .map_err(|err| LLMError::PluginError(err.to_string()))??;
                total += received;
                digests.push(format!("{received}:{hash:016x}"));
            }
            digests.dedup();
            Ok(CaseRun {
                digest: digests.join(","),
                items: total,
            })
        }
        Workload::ConcurrentCalls { calls } => {
            let messages = messages.ok_or_else(|| wrong_payload(workload))?;
            let mut tasks = Vec::with_capacity(calls);
            for _ in 0..calls {
                let provider = Arc::clone(&target.provider);
                let messages = Arc::clone(messages);
                tasks.push(tokio::spawn(async move {
                    provider.chat(&ChatCall::new(&messages)).await
                }));
            }
            let mut digests = Vec::new();
            for task in tasks {
                let output = task
                    .await
                    .map_err(|err| LLMError::PluginError(err.to_string()))??;
                digests.push(describe_output(&output));
            }
            let items = digests.len() as u64;
            digests.dedup();
            Ok(CaseRun {
                digest: digests.join(","),
                items,
            })
        }
        Workload::ResponseText { .. } => {
            let messages = messages.ok_or_else(|| wrong_payload(workload))?;
            let output = provider.chat(&ChatCall::new(messages)).await?;
            let text = output.text().unwrap_or_default();
            Ok(CaseRun {
                digest: describe_bytes(text.as_bytes(), verify),
                items: 1,
            })
        }
        Workload::RequestBinary { .. } => {
            let Payload::Stt(request) = payload else {
                return Err(wrong_payload(workload));
            };
            let response = provider.transcribe(request).await?;
            Ok(CaseRun {
                digest: response.text,
                items: 1,
            })
        }
        Workload::ResponseBinary { .. } => {
            let Payload::Tts(request) = payload else {
                return Err(wrong_payload(workload));
            };
            let response = provider.speech(request).await?;
            Ok(CaseRun {
                digest: describe_bytes(&response.audio, verify),
                items: 1,
            })
        }
    }
}

/// Builds the payload and runs `workload` once on `target`.
///
/// # Errors
///
/// Same as [`execute_prepared`].
pub async fn execute(
    workload: Workload,
    target: &Target,
    verify: bool,
) -> Result<CaseRun, LLMError> {
    execute_prepared(workload, &workload.prepare(), target, verify).await
}

/// Runs `case` once on `target` with full verification.
///
/// # Errors
///
/// Returns the provider's error.
pub async fn run_case_once(case: &Case, target: &Target) -> Result<CaseRun, LLMError> {
    execute(case.workload, target, true).await
}

/// Checks that every path returned the same result for `case`.
///
/// # Errors
///
/// Returns a message naming the case and the first path whose result differs from the first one.
pub fn check_paths_equal(case: &Case, results: &[(BenchPath, CaseRun)]) -> Result<(), String> {
    let Some((first_path, first)) = results.first() else {
        return Ok(());
    };
    for (path, run) in &results[1..] {
        if run != first {
            return Err(format!(
                "case {} differs on path {}: {:?} but {} returned {:?}",
                case.label(),
                path.name(),
                run,
                first_path.name(),
                first
            ));
        }
    }
    Ok(())
}

/// Runs `case` on every target and checks that the results are equal.
///
/// # Errors
///
/// Returns a message naming the case and the path that failed or differed.
pub async fn check_case(
    case: &Case,
    targets: &[Target],
) -> Result<Vec<(BenchPath, CaseRun)>, String> {
    let mut results = Vec::with_capacity(targets.len());
    for target in targets {
        let run = run_case_once(case, target).await.map_err(|err| {
            format!(
                "case {} failed on path {}: {err}",
                case.label(),
                target.path.name()
            )
        })?;
        results.push((target.path, run));
    }
    check_paths_equal(case, &results)?;
    Ok(results)
}

// ---- codec group -------------------------------------------------------------------------------------

/// Serialization format of the `codec` group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// MessagePack with named fields, as the native interface uses.
    Msgpack,
    /// JSON with base64 for binary data, as the Extism interface uses.
    Json,
}

impl Format {
    /// Both formats.
    pub const ALL: [Format; 2] = [Format::Msgpack, Format::Json];

    /// The name used in benchmark IDs.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Format::Msgpack => "msgpack",
            Format::Json => "json",
        }
    }
}

/// Direction of a codec measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecOp {
    /// Value to bytes.
    Encode,
    /// Bytes to value.
    Decode,
}

impl CodecOp {
    /// Both operations.
    pub const ALL: [CodecOp; 2] = [CodecOp::Encode, CodecOp::Decode];

    /// The name used in benchmark IDs.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            CodecOp::Encode => "encode",
            CodecOp::Decode => "decode",
        }
    }
}

/// The payloads of the `codec` group.
pub const CODEC_PAYLOADS: [&str; 4] = ["history_1000", "stream_chunk", "text_1MiB", "binary_1MiB"];

/// One `codec` measurement: `codec/<format>/<op>_<payload>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodecCase {
    /// Serialization format.
    pub format: Format,
    /// Encode or decode.
    pub op: CodecOp,
    /// One of [`CODEC_PAYLOADS`].
    pub payload: &'static str,
}

impl CodecCase {
    /// The benchmark ID.
    #[must_use]
    pub fn id(&self) -> String {
        format!(
            "codec/{}/{}_{}",
            self.format.name(),
            self.op.name(),
            self.payload
        )
    }
}

/// Every measurement of the `codec` group.
#[must_use]
pub fn codec_cases() -> Vec<CodecCase> {
    CODEC_PAYLOADS
        .into_iter()
        .flat_map(|payload| {
            Format::ALL.into_iter().flat_map(move |format| {
                CodecOp::ALL.into_iter().map(move |op| CodecCase {
                    format,
                    op,
                    payload,
                })
            })
        })
        .collect()
}

#[derive(Serialize, Deserialize)]
struct JsonBinary {
    data: String,
}

enum CodecData {
    History(Vec<ChatMessage>),
    Chunk(StreamItem),
    Text(String),
    Binary(Vec<u8>),
}

/// A payload of the `codec` group with both encodings prepared.
pub struct CodecFixture {
    data: CodecData,
    msgpack: Vec<u8>,
    json: Vec<u8>,
    /// Size of the unencoded payload, for throughput.
    pub payload_bytes: u64,
}

impl CodecFixture {
    /// Builds the payload named `payload` (one of [`CODEC_PAYLOADS`]).
    ///
    /// # Panics
    ///
    /// Panics on an unknown payload name or when encoding fails.
    #[must_use]
    pub fn new(payload: &str) -> Self {
        let (data, payload_bytes) = match payload {
            "history_1000" => {
                let messages = history(1000);
                let bytes = encoded_request_len(&messages) as u64;
                (CodecData::History(messages), bytes)
            }
            "stream_chunk" => (
                CodecData::Chunk(Ok(StreamChunk::Text("0123456789abcdef".into()))),
                16,
            ),
            "text_1MiB" => (CodecData::Text("x".repeat(1 << 20)), 1 << 20),
            "binary_1MiB" => (CodecData::Binary(audio(1 << 20)), 1 << 20),
            other => panic!("unknown codec payload {other}"),
        };
        let mut fixture = Self {
            data,
            msgpack: Vec::new(),
            json: Vec::new(),
            payload_bytes,
        };
        fixture.msgpack = fixture.encode(Format::Msgpack);
        fixture.json = fixture.encode(Format::Json);
        fixture
    }

    /// Encodes the payload.
    ///
    /// # Panics
    ///
    /// Panics when encoding fails, which a benchmark treats as a bug.
    #[must_use]
    pub fn encode(&self, format: Format) -> Vec<u8> {
        use base64::Engine as _;
        match (format, &self.data) {
            (Format::Msgpack, CodecData::History(v)) => native_abi::encode(v).expect("encode"),
            (Format::Msgpack, CodecData::Chunk(v)) => native_abi::encode(v).expect("encode"),
            (Format::Msgpack, CodecData::Text(v)) => native_abi::encode(v).expect("encode"),
            (Format::Msgpack, CodecData::Binary(v)) => {
                native_abi::encode(&SttRequest::default().audio(v.clone())).expect("encode")
            }
            (Format::Json, CodecData::History(v)) => serde_json::to_vec(v).expect("encode"),
            (Format::Json, CodecData::Chunk(v)) => serde_json::to_vec(v).expect("encode"),
            (Format::Json, CodecData::Text(v)) => serde_json::to_vec(v).expect("encode"),
            (Format::Json, CodecData::Binary(v)) => serde_json::to_vec(&JsonBinary {
                data: base64::engine::general_purpose::STANDARD.encode(v),
            })
            .expect("encode"),
        }
    }

    /// Decodes the prepared encoding; returns a size so the result can be `black_box`ed.
    ///
    /// # Panics
    ///
    /// Panics when decoding fails, which a benchmark treats as a bug.
    #[must_use]
    pub fn decode(&self, format: Format) -> usize {
        use base64::Engine as _;
        match (format, &self.data) {
            (Format::Msgpack, CodecData::History(_)) => {
                native_abi::decode::<Vec<ChatMessage>>(&self.msgpack)
                    .expect("decode")
                    .len()
            }
            (Format::Msgpack, CodecData::Chunk(_)) => usize::from(
                native_abi::decode::<StreamItem>(&self.msgpack)
                    .expect("decode")
                    .is_ok(),
            ),
            (Format::Msgpack, CodecData::Text(_)) => native_abi::decode::<String>(&self.msgpack)
                .expect("decode")
                .len(),
            (Format::Msgpack, CodecData::Binary(_)) => {
                native_abi::decode::<SttRequest>(&self.msgpack)
                    .expect("decode")
                    .audio
                    .len()
            }
            (Format::Json, CodecData::History(_)) => {
                serde_json::from_slice::<Vec<ChatMessage>>(&self.json)
                    .expect("decode")
                    .len()
            }
            (Format::Json, CodecData::Chunk(_)) => usize::from(
                serde_json::from_slice::<StreamItem>(&self.json)
                    .expect("decode")
                    .is_ok(),
            ),
            (Format::Json, CodecData::Text(_)) => serde_json::from_slice::<String>(&self.json)
                .expect("decode")
                .len(),
            (Format::Json, CodecData::Binary(_)) => {
                let wrapper: JsonBinary = serde_json::from_slice(&self.json).expect("decode");
                base64::engine::general_purpose::STANDARD
                    .decode(wrapper.data)
                    .expect("decode")
                    .len()
            }
        }
    }
}
