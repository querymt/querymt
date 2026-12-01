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
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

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
use querymt::plugin::host::PluginRegistry;
use querymt::plugin::host::ProviderConfig;
use querymt::plugin::host::native::NativeLoader;
use querymt::plugin::native_abi::{
    self, CallToolRequest, ChatRequestOwned, ChatRequestRef, OpenResult, StreamItem,
};
use querymt::plugin::{Fut, LLMProviderFactory};
use querymt::stt::{SttRequest, SttResponse};
use querymt::tts::{TtsRequest, TtsResponse};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{Stats, checksum, create_factory};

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

    /// The `native` target: the plugin library at `plugin`, loaded through the
    /// [`PluginRegistry`] and [`NativeLoader`] like any configured native provider.
    ///
    /// # Errors
    ///
    /// Returns the loader's error when the library is rejected, or the factory's error when
    /// it cannot open a provider.
    pub async fn native(plugin: &Path) -> Result<Self, LLMError> {
        let factory = load_native_factory(plugin).await?;
        Self::new(BenchPath::Native, factory)
    }
}

/// Loads the plugin at `plugin` through a [`PluginRegistry`] with a [`NativeLoader`], from a
/// providers entry built the way a config file would.
///
/// # Errors
///
/// Returns the loader's error.
pub async fn load_native_factory(plugin: &Path) -> Result<Arc<dyn LLMProviderFactory>, LLMError> {
    let entry: ProviderConfig = serde_json::from_value(serde_json::json!({
        "name": crate::FACTORY_NAME,
        "path": plugin.to_string_lossy(),
    }))
    .map_err(|err| LLMError::InvalidRequest(err.to_string()))?;
    let mut registry = PluginRegistry::empty();
    registry.register_loader(Box::new(NativeLoader));
    registry.load_and_process_plugin(&entry).await
}

/// The three targets of a run, in report order, with the plugin at `plugin` as the native one.
///
/// # Errors
///
/// Returns a message naming the path that could not be set up.
pub async fn all_targets(plugin: &Path) -> Result<Vec<Target>, String> {
    Ok(vec![
        Target::in_process().map_err(|err| format!("in_process target: {err}"))?,
        Target::codec_only().map_err(|err| format!("codec_only target: {err}"))?,
        Target::native(plugin)
            .await
            .map_err(|err| format!("native target ({}): {err}", plugin.display()))?,
    ])
}

// ---- locating and vetting the plugin ---------------------------------------------------------------

/// The command that builds the plugin the way the benchmark needs it.
pub const OPTIMIZED_BUILD_COMMAND: &str = "cargo build --release -p querymt-native-plugin-fixture";

/// Finds the plugin library: `QMT_NATIVE_FIXTURE_PATH` when set, otherwise the `cdylib` of a
/// nested `cargo build`. The build is optimized (`--release`) when this crate itself is, so the
/// benchmark and the report get an optimized plugin.
///
/// # Errors
///
/// Returns a message when the variable names no file, the build fails or it produces no library.
pub fn fixture_library() -> Result<PathBuf, String> {
    static LIBRARY: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    LIBRARY.get_or_init(locate_fixture_library).clone()
}

/// How long the nested build may wait for the lock of the target directory while another cargo
/// process holds it. Past this it fails instead of waiting for ever.
const LOCK_WAIT_LIMIT: Duration = Duration::from_secs(180);

/// How long the nested build may take in all. A first build compiles the plugin's own feature
/// set of `querymt`; later builds only find everything fresh.
const BUILD_TIME_LIMIT: Duration = Duration::from_secs(15 * 60);

/// Whether cargo (or nextest) sets `name` for the running test, benchmark or example. The
/// nested cargo must not inherit these: build scripts that declare them with
/// `rerun-if-env-changed` (ring declares `OUT_DIR`, `CARGO_MANIFEST_DIR` and `CARGO_PKG_NAME`)
/// would see other values than in the outer build, and the two builds would keep rebuilding the
/// same dependencies for each other.
fn set_for_the_running_crate(name: &str) -> bool {
    matches!(
        name,
        "OUT_DIR"
            | "CARGO_MANIFEST_DIR"
            | "CARGO_MANIFEST_PATH"
            | "CARGO_MANIFEST_LINKS"
            | "CARGO_CRATE_NAME"
            | "CARGO_BIN_NAME"
            | "CARGO_PRIMARY_PACKAGE"
            | "CARGO_TARGET_TMPDIR"
            | "CARGO_RUSTC_CURRENT_DIR"
    ) || name.starts_with("CARGO_PKG_")
        || name.starts_with("CARGO_BIN_EXE_")
}

fn locate_fixture_library() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("QMT_NATIVE_FIXTURE_PATH") {
        let path = PathBuf::from(path);
        return if path.is_file() {
            Ok(path)
        } else {
            Err(format!(
                "QMT_NATIVE_FIXTURE_PATH names {}, which is not a file",
                path.display()
            ))
        };
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "build",
            "-p",
            "querymt-native-plugin-fixture",
            "--lib",
            "--message-format=json",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !cfg!(debug_assertions) {
        command.arg("--release");
    }
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(set_for_the_running_crate) {
            command.env_remove(&name);
        }
    }
    let stdout = run_bounded_build(command)?;
    cdylib_from_cargo_messages(&String::from_utf8_lossy(&stdout))
        .ok_or_else(|| "cargo built no cdylib for querymt-native-plugin-fixture".to_string())
}

/// Runs the nested build within [`BUILD_TIME_LIMIT`], and within [`LOCK_WAIT_LIMIT`] while cargo
/// reports that it waits for a lock. Returns the JSON messages cargo wrote to stdout.
///
/// Both pipes are drained on their own threads, so cargo never blocks on a full pipe. A build
/// that fails or runs out of time is reported with cargo's stderr.
fn run_bounded_build(mut command: Command) -> Result<Vec<u8>, String> {
    let mut child = command
        .spawn()
        .map_err(|err| format!("cannot run cargo to build the fixture plugin: {err}"))?;
    // cargo's stderr, and since when its last line says it waits for a lock.
    let progress = Arc::new(Mutex::new((String::new(), None::<Instant>)));
    let stderr_reader = child.stderr.take().map(|stderr| {
        let progress = Arc::clone(&progress);
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let mut progress = progress.lock().unwrap_or_else(PoisonError::into_inner);
                progress.1 = line
                    .contains("Blocking waiting for file lock")
                    .then(Instant::now);
                progress.0.push_str(&line);
                progress.0.push('\n');
            }
        })
    });
    let stdout_reader = child.stdout.take().map(|mut stdout| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            // A read error leaves the messages read so far; the cdylib lookup reports the rest.
            let _ = stdout.read_to_end(&mut bytes);
            bytes
        })
    });
    let started = Instant::now();
    let outcome = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {}
            Err(err) => break Err(format!("waiting for cargo failed: {err}")),
        }
        let blocked_since = progress.lock().unwrap_or_else(PoisonError::into_inner).1;
        if blocked_since.is_some_and(|since| since.elapsed() > LOCK_WAIT_LIMIT) {
            break Err(format!(
                "building the fixture plugin waited more than {} s for a lock that another \
                 cargo process holds",
                LOCK_WAIT_LIMIT.as_secs()
            ));
        }
        if started.elapsed() > BUILD_TIME_LIMIT {
            break Err(format!(
                "building the fixture plugin took more than {} s",
                BUILD_TIME_LIMIT.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if outcome.is_err() {
        // Ends the build, which closes its pipes and lets the readers finish.
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Some(reader) = stderr_reader {
        let _ = reader.join();
    }
    let stdout = stdout_reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    let stderr = std::mem::take(&mut progress.lock().unwrap_or_else(PoisonError::into_inner).0);
    match outcome {
        Ok(status) if status.success() => Ok(stdout),
        Ok(status) => Err(format!(
            "building the fixture plugin failed ({status}):\n{stderr}"
        )),
        Err(reason) => Err(format!(
            "{reason}; build it with `cargo build -p querymt-native-plugin-fixture --lib` (add \
             `--release` for the benchmark) and set QMT_NATIVE_FIXTURE_PATH to the library, or \
             retry when no other cargo command uses the target directory:\n{stderr}"
        )),
    }
}

/// The fixture's shared library named by the last matching `compiler-artifact` message.
fn cdylib_from_cargo_messages(stdout: &str) -> Option<PathBuf> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|message| message["reason"] == "compiler-artifact")
        .filter(|message| {
            message["package_id"]
                .as_str()
                .is_some_and(|id| id.contains("querymt-native-plugin-fixture"))
                && message["target"]["crate_types"]
                    .as_array()
                    .is_some_and(|types| types.iter().any(|t| t == "cdylib"))
        })
        .filter_map(|message| {
            message["filenames"].as_array()?.iter().find_map(|name| {
                let name = Path::new(name.as_str()?);
                (name.extension()? == std::env::consts::DLL_EXTENSION).then(|| name.to_path_buf())
            })
        })
        .next_back()
}

/// Refuses a plugin built without optimizations.
///
/// # Errors
///
/// Returns a message naming the plugin file and the build command when `opt_level` is `0`.
pub fn refuse_unoptimized(plugin: &Path, opt_level: &str) -> Result<(), String> {
    if opt_level == "0" {
        Err(format!(
            "refusing to time {}: the plugin was built without optimizations (opt-level 0); \
             build it with `{OPTIMIZED_BUILD_COMMAND}` and point QMT_NATIVE_FIXTURE_PATH at the \
             result, or unset the variable to let the benchmark build it",
            plugin.display()
        ))
    } else {
        Ok(())
    }
}

/// Longest time one untimed case run or `stats` read may take. A call or stream that never ends
/// (a lost `done` or `resume`) then fails with a message naming it, instead of hanging the
/// benchmark, the report or a test. The slowest run, a 16 MiB case in a debug build, takes a few
/// seconds.
pub const CALL_TIME_LIMIT: Duration = Duration::from_secs(60);

/// Awaits `future` for at most [`CALL_TIME_LIMIT`]. Timed loops do not use it, because the timer
/// would be part of the measurement.
///
/// # Errors
///
/// Returns the error of `future`, or an [`LLMError::GenericError`] naming `what` when the limit
/// passes first.
pub async fn within_call_time_limit<T>(
    what: impl FnOnce() -> String,
    future: impl Future<Output = Result<T, LLMError>>,
) -> Result<T, LLMError> {
    tokio::time::timeout(CALL_TIME_LIMIT, future)
        .await
        .unwrap_or_else(|_| {
            Err(LLMError::GenericError(format!(
                "{} did not finish within {} s",
                what(),
                CALL_TIME_LIMIT.as_secs()
            )))
        })
}

/// The counters of the plugin that `provider` talks to, read through its `stats` command.
///
/// # Errors
///
/// Returns the provider's error, a plugin error when the answer is not [`Stats`] JSON, or an
/// error when the call takes longer than [`CALL_TIME_LIMIT`].
pub async fn plugin_stats(provider: &dyn LLMProvider) -> Result<Stats, LLMError> {
    let messages = text_request("stats");
    let output = within_call_time_limit(
        || "the stats call".to_string(),
        provider.chat(&ChatCall::new(&messages)),
    )
    .await?;
    serde_json::from_str(&output.text().unwrap_or_default())
        .map_err(|err| LLMError::PluginError(format!("stats answer is not JSON: {err}")))
}

/// Stops with an error unless the plugin behind `target` (loaded from `plugin`) was built with
/// optimizations. Benchmarks and the report call it before timing anything.
///
/// # Errors
///
/// Returns the message of [`refuse_unoptimized`], or the failure to read the plugin's stats.
pub async fn require_optimized_plugin(target: &Target, plugin: &Path) -> Result<(), String> {
    let stats = plugin_stats(&*target.provider)
        .await
        .map_err(|err| format!("cannot read stats of {}: {err}", plugin.display()))?;
    refuse_unoptimized(plugin, &stats.opt_level)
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

/// Issues one chat call, polls it once with a no-op waker and reports how long that took on the
/// calling thread: the time from issuing the call until it first yields, which is what the
/// `call_return` group measures.
///
/// The second value is the call's result when it is known: always when `finish` is set (a call
/// still pending after the first poll is then awaited, outside the timing), otherwise only when
/// the first poll already completed it. A call that is neither finished nor ready is dropped, which
/// cancels it. A call may finish within its first poll: the plugin interface allows the plugin
/// to answer before `call` returns, so a pending first poll is not guaranteed.
pub async fn call_return(
    provider: &dyn LLMProvider,
    messages: &[ChatMessage],
    finish: bool,
) -> (Duration, Option<Result<ChatOutput, LLMError>>) {
    let chat_call = ChatCall::new(messages);
    let start = Instant::now();
    let future = provider.chat(&chat_call);
    let mut future = std::pin::pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    let first = future.as_mut().poll(&mut cx);
    let elapsed = start.elapsed();
    match first {
        Poll::Ready(result) => (elapsed, Some(result)),
        Poll::Pending if finish => (elapsed, Some(future.await)),
        Poll::Pending => (elapsed, None),
    }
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

/// Runs `count` futures from `make` as tasks and returns their results in spawn order. The first
/// error, or dropping the returned future (a timeout), aborts every task still running instead of
/// leaving it detached.
async fn join_in_order<T, F>(
    count: usize,
    mut make: impl FnMut(usize) -> F,
) -> Result<Vec<T>, LLMError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, LLMError>> + Send + 'static,
{
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..count {
        let future = make(index);
        tasks.spawn(async move { (index, future.await) });
    }
    let mut results: Vec<Option<T>> = (0..count).map(|_| None).collect();
    while let Some(joined) = tasks.join_next().await {
        let (index, result) = joined.map_err(|err| LLMError::PluginError(err.to_string()))?;
        results[index] = Some(result?);
    }
    Ok(results.into_iter().flatten().collect())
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
            let results = join_in_order(streams, |_| {
                let provider = Arc::clone(&target.provider);
                let messages = Arc::clone(messages);
                async move { consume_stream(&*provider, &messages, verify).await }
            })
            .await?;
            let total = results.iter().map(|(received, _)| received).sum();
            let mut digests: Vec<String> = results
                .iter()
                .map(|(received, hash)| format!("{received}:{hash:016x}"))
                .collect();
            digests.dedup();
            Ok(CaseRun {
                digest: digests.join(","),
                items: total,
            })
        }
        Workload::ConcurrentCalls { calls } => {
            let messages = messages.ok_or_else(|| wrong_payload(workload))?;
            let outputs = join_in_order(calls, |_| {
                let provider = Arc::clone(&target.provider);
                let messages = Arc::clone(messages);
                async move { provider.chat(&ChatCall::new(&messages)).await }
            })
            .await?;
            let mut digests: Vec<String> = outputs.iter().map(describe_output).collect();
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

/// Builds the payload and runs `workload` once on `target`, within [`CALL_TIME_LIMIT`].
///
/// # Errors
///
/// Same as [`execute_prepared`], or an error when the run takes longer than [`CALL_TIME_LIMIT`].
pub async fn execute(
    workload: Workload,
    target: &Target,
    verify: bool,
) -> Result<CaseRun, LLMError> {
    let payload = workload.prepare();
    within_call_time_limit(
        || format!("{workload:?} on path {}", target.path.name()),
        execute_prepared(workload, &payload, target, verify),
    )
    .await
}

/// Runs `case` once on `target` with full verification.
///
/// # Errors
///
/// Returns the provider's error, or an error when the run takes longer than
/// [`CALL_TIME_LIMIT`].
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

// ---- report ---------------------------------------------------------------------------------------------

/// Number of calls the report times per latency case and path.
pub const REPORT_CALLS: usize = 1000;

/// Tail latency of one case on one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    /// Median.
    pub p50: Duration,
    /// 90th percentile.
    pub p90: Duration,
    /// 99th percentile.
    pub p99: Duration,
    /// Slowest sample.
    pub max: Duration,
}

/// The nearest-rank percentile `percent` (0 to 100) of `sorted`, which must be sorted ascending.
///
/// # Panics
///
/// Panics when `sorted` is empty.
#[must_use]
pub fn percentile(sorted: &[Duration], percent: f64) -> Duration {
    assert!(!sorted.is_empty(), "no samples");
    let rank = ((percent / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// Sorts `samples` and returns their percentiles.
///
/// # Panics
///
/// Panics when `samples` is empty.
#[must_use]
pub fn summarize(samples: &mut [Duration]) -> Summary {
    samples.sort_unstable();
    Summary {
        p50: percentile(samples, 50.0),
        p90: percentile(samples, 90.0),
        p99: percentile(samples, 99.0),
        max: samples[samples.len() - 1],
    }
}

/// Mebibytes per second for `bytes` moved in `elapsed`.
#[must_use]
pub fn mib_per_second(bytes: u64, elapsed: Duration) -> f64 {
    bytes as f64 / f64::from(1u32 << 20) / elapsed.as_secs_f64()
}

fn format_duration(duration: Duration) -> String {
    let nanos = duration.as_nanos();
    if nanos < 1_000 {
        format!("{nanos} ns")
    } else if nanos < 1_000_000 {
        format!("{:.1} µs", nanos as f64 / 1e3)
    } else if nanos < 1_000_000_000 {
        format!("{:.2} ms", nanos as f64 / 1e6)
    } else {
        format!("{:.2} s", nanos as f64 / 1e9)
    }
}

fn table(header: &str, rows: impl Iterator<Item = (String, [String; 3])>) -> String {
    let mut out = format!("| {header} | in_process | codec_only | native |\n|---|---|---|---|\n");
    for (label, [in_process, codec_only, native]) in rows {
        out.push_str(&format!(
            "| {label} | {in_process} | {codec_only} | {native} |\n"
        ));
    }
    out
}

/// Markdown table of latency rows: one row per case, the three paths side by side, each cell
/// `p50 / p90 / p99 / max`. Rows are `(case label, summaries in `BenchPath::ALL` order)`.
#[must_use]
pub fn render_latency_table(rows: &[(String, [Summary; 3])]) -> String {
    table(
        "case (p50 / p90 / p99 / max)",
        rows.iter().map(|(label, summaries)| {
            (
                label.clone(),
                summaries.map(|s| {
                    format!(
                        "{} / {} / {} / {}",
                        format_duration(s.p50),
                        format_duration(s.p90),
                        format_duration(s.p99),
                        format_duration(s.max)
                    )
                }),
            )
        }),
    )
}

/// Markdown table of bandwidth rows: one row per case, the three paths side by side, in MiB/s.
/// Rows are `(case label, MiB/s in `BenchPath::ALL` order)`.
#[must_use]
pub fn render_bandwidth_table(rows: &[(String, [f64; 3])]) -> String {
    table(
        "case (MiB/s)",
        rows.iter()
            .map(|(label, values)| (label.clone(), values.map(|v| format!("{v:.1} MiB/s")))),
    )
}

/// Whether the report shows `case` as tail latency (rather than bandwidth).
fn is_latency_case(case: &Case) -> bool {
    matches!(case.group, "latency" | "history" | "call_return")
}

/// Times `calls` runs of `case` on `target`, one sample per call. For `call_return` the sample
/// is the time of the first poll; otherwise the time of the whole round trip.
///
/// # Errors
///
/// Returns the provider's error.
pub async fn measure_latency(
    case: &Case,
    target: &Target,
    calls: usize,
) -> Result<Vec<Duration>, LLMError> {
    let payload = case.workload.prepare();
    let mut samples = Vec::with_capacity(calls);
    // Warm-up: first calls pay for lazily created threads and buffers.
    for _ in 0..(calls / 20).max(5) {
        execute_prepared(case.workload, &payload, target, false).await?;
    }
    for _ in 0..calls {
        let start = std::time::Instant::now();
        match (case.workload, &payload) {
            (Workload::CallReturn { .. }, Payload::Messages(messages)) => {
                let (elapsed, _) = call_return(&*target.provider, messages, false).await;
                samples.push(elapsed);
            }
            _ => {
                std::hint::black_box(
                    execute_prepared(case.workload, &payload, target, false).await?,
                );
                samples.push(start.elapsed());
            }
        }
    }
    Ok(samples)
}

/// MiB per second of `case` on `target`: it repeats the case for about `budget` (at least
/// three runs) and divides the payload bytes by the elapsed time.
///
/// # Errors
///
/// Returns the provider's error.
pub async fn measure_bandwidth(
    case: &Case,
    target: &Target,
    budget: Duration,
) -> Result<f64, LLMError> {
    let Some(CaseThroughput::Bytes(bytes)) = case.throughput() else {
        return Err(LLMError::InvalidRequest(format!(
            "{} has no byte throughput",
            case.label()
        )));
    };
    let payload = case.workload.prepare();
    execute_prepared(case.workload, &payload, target, false).await?;
    let start = std::time::Instant::now();
    let mut runs = 0u64;
    while runs < 3 || start.elapsed() < budget {
        std::hint::black_box(execute_prepared(case.workload, &payload, target, false).await?);
        runs += 1;
    }
    Ok(mib_per_second(bytes * runs, start.elapsed()))
}

/// Runs the report cases on all three paths and renders the Markdown report: a header naming
/// the plugin and the machine, the latency table and the bandwidth table.
///
/// # Errors
///
/// Returns a message when the plugin cannot be loaded, was built without optimizations, a
/// path disagrees with another on a case, or a measurement fails.
pub async fn run_report(plugin: &Path, calls: usize) -> Result<String, String> {
    let targets = all_targets(plugin).await?;
    let native = targets.last().ok_or("no native target")?;
    require_optimized_plugin(native, plugin).await?;
    let stats = plugin_stats(&*native.provider)
        .await
        .map_err(|err| err.to_string())?;

    let mut latency_rows = Vec::new();
    let mut bandwidth_rows = Vec::new();
    for case in cases() {
        let is_latency = is_latency_case(&case);
        if !is_latency && case.group != "bandwidth" {
            continue;
        }
        // The same equality check as the benchmark, before timing the case.
        check_case(&case, &targets).await?;
        if is_latency {
            let mut summaries = Vec::new();
            for target in &targets {
                let mut samples = measure_latency(&case, target, calls)
                    .await
                    .map_err(|err| format!("{} on {}: {err}", case.label(), target.path.name()))?;
                summaries.push(summarize(&mut samples));
            }
            let summaries: [Summary; 3] = summaries
                .try_into()
                .map_err(|_| "expected three paths".to_string())?;
            latency_rows.push((case.label(), summaries));
        } else {
            let mut values = Vec::new();
            for target in &targets {
                values.push(
                    measure_bandwidth(&case, target, Duration::from_millis(500))
                        .await
                        .map_err(|err| {
                            format!("{} on {}: {err}", case.label(), target.path.name())
                        })?,
                );
            }
            let values: [f64; 3] = values
                .try_into()
                .map_err(|_| "expected three paths".to_string())?;
            bandwidth_rows.push((case.label(), values));
        }
    }

    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    Ok(format!(
        "# Native plugin interface report\n\n\
         - plugin: `{}`\n- plugin compiler: `{}`, opt-level {}\n- host: {} {}, {} CPUs\n\
         - calls per latency case and path: {calls}\n\n\
         ## Latency\n\n{}\n## Bandwidth\n\n{}",
        plugin.display(),
        stats.rustc,
        stats.opt_level,
        std::env::consts::OS,
        std::env::consts::ARCH,
        cpus,
        render_latency_table(&latency_rows),
        render_bandwidth_table(&bandwidth_rows),
    ))
}
