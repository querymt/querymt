//! Host side of the native plugin ABI.
//!
//! [`NativeLoader`] opens a plugin library, checks the ABI version it reports before it calls
//! anything else, and wraps the plugin's function table in a [`NativeFactoryProxy`]. Providers
//! come back as [`NativeProviderProxy`]. Only serialized bytes and C function pointers cross the
//! boundary (see [`crate::plugin::native_abi`]).
//!
//! Libraries are leaked on purpose: a loaded plugin stays mapped until the process exits, so
//! providers, in-flight calls and streams can never outlive the library's code. Loading the same
//! file again reuses the loaded library and does not initialize it again.
//!
//! Host callbacks (`emit`, `done` and the log callback) run on plugin threads. They never block
//! and never unwind: each wraps its body in `catch_unwind`.
#![deny(clippy::undocumented_unsafe_blocks, unsafe_op_in_unsafe_fn)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::c_void;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::task::{Context, Poll, Waker};

use async_trait::async_trait;
use futures::Stream;
use futures::task::AtomicWaker;
use libloading::Library;
use serde::de::DeserializeOwned;
#[cfg(feature = "tracing")]
use tracing::instrument;

use crate::chat::{
    ChatCall, ChatCapabilities, ChatOutput, ChatOutputProvenance, ChatProvider, ChatStream,
    StreamChunk, Tool, ToolResultPart, chunk_is_terminal,
};
use crate::completion::{CompletionProvider, CompletionRequest, CompletionResponse};
use crate::embedding::EmbeddingProvider;
use crate::error::{LLMError, LLMErrorPayload};
pub use crate::plugin::NATIVE_PLUGIN_ABI;
use crate::plugin::native_abi::{
    self, CallId, CallStatus, CallToolRequest, ChatRequestRef, Describe, EmitControl,
    FACTORY_TARGET, NativeCodecError, NativeOp, OpenResult, ProviderHandle, QmtBytes, QmtHost,
    QmtNativePlugin, QmtSink, StreamItem,
};
use crate::plugin::{
    Fut, LLMProviderFactory,
    host::{PluginLoader, PluginType, ProviderConfig, ProviderPlugin},
};
use crate::stt::{SttRequest, SttResponse};
use crate::tts::{TtsRequest, TtsResponse};
use crate::{LLMProvider, auth};

/// Undelivered chunks the host holds per stream before it pauses the plugin.
const STREAM_PAUSE_AT: usize = 1024;
/// Undelivered chunks at or below which a paused stream is resumed.
const STREAM_RESUME_AT: usize = 256;
/// Extra bytes reserved on top of the previous request size.
const REQUEST_SLACK: usize = 256;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- errors -------------------------------------------------------------------------------------------

/// Why a native plugin library could not be loaded.
#[derive(Debug, thiserror::Error)]
enum NativeLoadError {
    #[error("cannot open native plugin {}: {message}", .path.display())]
    Open { path: PathBuf, message: String },
    #[error(
        "native plugin {} reports ABI version {plugin}, but the host supports ABI version {host}",
        .path.display()
    )]
    AbiMismatch {
        path: PathBuf,
        plugin: u32,
        host: u32,
    },
    #[error(
        "{} is not a QueryMT native plugin for ABI {host}: it exports the previous native interface \
         ({symbol}); install a plugin built for this host or, for HTTP providers, use the Wasm plugin",
        .path.display()
    )]
    PreviousInterface {
        path: PathBuf,
        symbol: &'static str,
        host: u32,
    },
    #[error(
        "{} is not a QueryMT native plugin for ABI {host}: it exports no querymt_native_plugin_abi",
        .path.display()
    )]
    MissingAbiSymbol { path: PathBuf, host: u32 },
    #[error("native plugin {} exports no querymt_native_plugin function table", .path.display())]
    MissingTable { path: PathBuf },
    #[error("native plugin {} returned no function table", .path.display())]
    NullTable { path: PathBuf },
    #[error(
        "native plugin {} has a function table of {actual} bytes, the host needs {expected}",
        .path.display()
    )]
    TableSize {
        path: PathBuf,
        actual: usize,
        expected: usize,
    },
    #[error("native plugin {} failed to initialize (code {code})", .path.display())]
    InitFailed { path: PathBuf, code: u32 },
    #[error(
        "native plugin {} is configured with plugin_api {configured}, but the host supports ABI version {host}",
        .path.display()
    )]
    ConfiguredAbi {
        path: PathBuf,
        configured: u32,
        host: u32,
    },
}

impl From<NativeLoadError> for LLMError {
    fn from(err: NativeLoadError) -> Self {
        LLMError::PluginError(err.to_string())
    }
}

// ---- loaded libraries ---------------------------------------------------------------------------------

/// Highest log level set through [`set_plugin_max_log_level`]; `usize::MAX` when never set.
static PLUGIN_MAX_LOG_LEVEL: AtomicUsize = AtomicUsize::new(usize::MAX);
/// Process-global call IDs. `cancel` and `resume` take no target, so an ID must be unique across
/// every provider of a library; a counter is all that takes.
static NEXT_CALL_ID: AtomicU64 = AtomicU64::new(1);

type LibraryMap = Mutex<HashMap<PathBuf, &'static LoadedLibrary>>;

fn libraries() -> &'static LibraryMap {
    static LIBRARIES: OnceLock<LibraryMap> = OnceLock::new();
    LIBRARIES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A native plugin library that passed the handshake. It is never unloaded.
pub(crate) struct LoadedLibrary {
    table: &'static QmtNativePlugin,
    path: PathBuf,
    /// Live [`NativeFactoryProxy`]s of this library. The last one to go releases the plugin's
    /// factory with `close(FACTORY_TARGET)`.
    factory_proxies: AtomicUsize,
}

impl LoadedLibrary {
    /// Builds an entry from a function table without `dlopen`, calling `init` once. Unit tests use
    /// it to drive the host proxies against a shim linked into the test binary.
    ///
    /// # Errors
    ///
    /// Fails when the table is too small or `init` reports a failure.
    #[cfg(test)]
    pub(crate) fn from_table(
        table: &'static QmtNativePlugin,
    ) -> Result<&'static LoadedLibrary, LLMError> {
        Ok(Self::init(
            table,
            PathBuf::from("<table>"),
            plugin_log_level(),
        )?)
    }

    fn init(
        table: &'static QmtNativePlugin,
        path: PathBuf,
        max_log_level: u32,
    ) -> Result<&'static LoadedLibrary, NativeLoadError> {
        let expected = std::mem::size_of::<QmtNativePlugin>();
        if (table.size as usize) < expected {
            return Err(NativeLoadError::TableSize {
                path,
                actual: table.size as usize,
                expected,
            });
        }
        let host = QmtHost {
            size: std::mem::size_of::<QmtHost>() as u32,
            max_log_level,
            log: host_log_callback,
        };
        // SAFETY: `host` is a valid `QmtHost` for the duration of the call, and `table.init` is
        // the function the plugin put in its table for this purpose.
        let code = unsafe { (table.init)(&host) };
        if code != 0 {
            return Err(NativeLoadError::InitFailed { path, code });
        }
        Ok(Box::leak(Box::new(LoadedLibrary {
            table,
            path,
            factory_proxies: AtomicUsize::new(0),
        })))
    }

    /// Loads the library at `path`, or returns the entry loaded earlier from the same file.
    ///
    /// Loads are serialized by their own lock, so a file is initialized once. The library map is
    /// locked only for map operations, never while plugin code runs: a plugin that logs from `init`
    /// can never wait on a thread that holds the map in [`set_plugin_max_log_level`].
    fn load(path: &Path) -> Result<&'static LoadedLibrary, NativeLoadError> {
        static LOADING: Mutex<()> = Mutex::new(());

        let canonical = std::fs::canonicalize(path).map_err(|err| NativeLoadError::Open {
            path: path.to_path_buf(),
            message: err.to_string(),
        })?;
        let _loading = lock(&LOADING);
        if let Some(library) = lock(libraries()).get(&canonical) {
            return Ok(library);
        }
        // SAFETY: opening a library runs its initializers; the user configured this plugin.
        let library = unsafe { Library::new(&canonical) }.map_err(|err| NativeLoadError::Open {
            path: canonical.clone(),
            message: format!("{err:#}"),
        })?;
        let table = Self::handshake(&library, &canonical)?;
        // The library stays mapped until the process exits.
        std::mem::forget(library);
        let level = plugin_log_level();
        let entry = Self::init(table, canonical.clone(), level)?;
        let latest = {
            let mut loaded = lock(libraries());
            loaded.insert(canonical, entry);
            plugin_log_level()
        };
        // A level set while `init` ran did not reach this library yet.
        if latest != level {
            // SAFETY: `set_max_log_level` is part of the table the library passed the handshake
            // with.
            unsafe { (table.set_max_log_level)(latest) };
        }
        Ok(entry)
    }

    /// Reads the ABI version and the function table. Nothing else of the plugin runs before the
    /// version is known to match.
    fn handshake(
        library: &Library,
        path: &Path,
    ) -> Result<&'static QmtNativePlugin, NativeLoadError> {
        type AbiFn = unsafe extern "C" fn() -> u32;
        type TableFn = unsafe extern "C" fn() -> *const QmtNativePlugin;

        // SAFETY: the symbol is looked up by its documented name and signature.
        let abi = match unsafe { library.get::<AbiFn>(b"querymt_native_plugin_abi\0") } {
            // SAFETY: the plugin's `querymt_native_plugin_abi` takes no arguments.
            Ok(symbol) => unsafe { symbol() },
            Err(_) => {
                for symbol in [
                    "querymt_plugin_api",
                    "plugin_factory",
                    "plugin_http_factory",
                ] {
                    let name = format!("{symbol}\0");
                    // SAFETY: only the presence of the symbol is tested; it is never called.
                    if unsafe { library.get::<*const ()>(name.as_bytes()) }.is_ok() {
                        return Err(NativeLoadError::PreviousInterface {
                            path: path.to_path_buf(),
                            symbol,
                            host: NATIVE_PLUGIN_ABI,
                        });
                    }
                }
                return Err(NativeLoadError::MissingAbiSymbol {
                    path: path.to_path_buf(),
                    host: NATIVE_PLUGIN_ABI,
                });
            }
        };
        if abi != NATIVE_PLUGIN_ABI {
            return Err(NativeLoadError::AbiMismatch {
                path: path.to_path_buf(),
                plugin: abi,
                host: NATIVE_PLUGIN_ABI,
            });
        }
        // SAFETY: the symbol is looked up by its documented name and signature.
        let table_fn =
            unsafe { library.get::<TableFn>(b"querymt_native_plugin\0") }.map_err(|_| {
                NativeLoadError::MissingTable {
                    path: path.to_path_buf(),
                }
            })?;
        // SAFETY: `querymt_native_plugin` takes no arguments.
        let table = unsafe { table_fn() };
        if table.is_null() {
            return Err(NativeLoadError::NullTable {
                path: path.to_path_buf(),
            });
        }
        // The table may be shorter than the host's: read only its leading `size` field before a
        // reference to the whole table exists.
        // SAFETY: `table` is non-null and points at a plugin table whose first field is the
        // `u32` size (`#[repr(C)]`), which every table version carries.
        let size = unsafe { table.cast::<u32>().read() };
        let expected = std::mem::size_of::<QmtNativePlugin>();
        if (size as usize) < expected {
            return Err(NativeLoadError::TableSize {
                path: path.to_path_buf(),
                actual: size as usize,
                expected,
            });
        }
        // SAFETY: the table is non-null and at least as large as `QmtNativePlugin`; it is a
        // static in the plugin and the library is never unloaded, so the reference is valid for
        // the rest of the process.
        unsafe { table.as_ref() }.ok_or_else(|| NativeLoadError::NullTable {
            path: path.to_path_buf(),
        })
    }
}

/// Sets the highest log level native plugins forward to the host logger.
///
/// It applies to every plugin loaded so far; a plugin loaded later starts with this level.
/// Without a call, a plugin starts with `log::max_level()` at its load time.
pub fn set_plugin_max_log_level(level: log::LevelFilter) {
    // The map is locked only to store the level and take the tables; plugin code runs after
    // the lock is released.
    let tables: Vec<&'static QmtNativePlugin> = {
        let loaded = lock(libraries());
        PLUGIN_MAX_LOG_LEVEL.store(level as usize, Ordering::Relaxed);
        loaded.values().map(|library| library.table).collect()
    };
    for table in tables {
        // SAFETY: `set_max_log_level` is part of the table the library passed the handshake with.
        unsafe { (table.set_max_log_level)(level as u32) };
    }
}

/// The log level a plugin loaded now starts with: the level set through
/// [`set_plugin_max_log_level`], or `log::max_level()` when none was set.
fn plugin_log_level() -> u32 {
    let stored = PLUGIN_MAX_LOG_LEVEL.load(Ordering::Relaxed);
    if stored == usize::MAX {
        log::max_level() as u32
    } else {
        stored as u32
    }
}

/// Host side of the plugin's log callback: forwards the record to the host's `log` logger.
///
/// # Safety
///
/// `target` and `message` must be valid for the duration of the call.
unsafe extern "C" fn host_log_callback(level: u32, target: QmtBytes, message: QmtBytes) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let level = match level {
            1 => log::Level::Error,
            2 => log::Level::Warn,
            3 => log::Level::Info,
            4 => log::Level::Debug,
            5 => log::Level::Trace,
            _ => return,
        };
        // SAFETY: the plugin passes buffers valid for this call.
        let (target, message) = unsafe { (target.as_slice(), message.as_slice()) };
        let target = std::str::from_utf8(target).unwrap_or("plugin");
        let message = String::from_utf8_lossy(message);
        log::log!(target: target, level, "{message}");
    }));
}

// ---- calls ------------------------------------------------------------------------------------------------

/// Turns the status and payload of `done` into the call's result.
fn decode_outcome<T: DeserializeOwned>(status: u32, payload: &[u8]) -> Result<T, LLMError> {
    match CallStatus::try_from(status) {
        Ok(CallStatus::Ok) => native_abi::decode::<T>(payload).map_err(LLMError::from),
        Ok(CallStatus::Error) => Err(error_from_payload(payload)),
        Ok(CallStatus::Panic) => Err(LLMError::PluginError(format!(
            "native plugin panicked: {}",
            String::from_utf8_lossy(payload)
        ))),
        Ok(CallStatus::Cancelled) => Err(LLMError::PluginError(
            "native plugin call was cancelled".into(),
        )),
        Err(err) => Err(LLMError::PluginError(err.to_string())),
    }
}

fn error_from_payload(payload: &[u8]) -> LLMError {
    match native_abi::decode::<LLMErrorPayload>(payload) {
        Ok(payload) => LLMError::from_payload(payload),
        Err(err) => LLMError::from(err),
    }
}

/// Sink callback for calls that never stream: stop at once.
///
/// # Safety
///
/// Never dereferences its arguments.
unsafe extern "C" fn emit_unexpected(_ctx: *mut c_void, _item: QmtBytes) -> u32 {
    EmitControl::Stop as u32
}

struct UnaryState<T> {
    result: Mutex<Option<Result<T, LLMError>>>,
    waker: AtomicWaker,
}

/// `done` of a unary call: stores the decoded result and wakes the waiting future.
///
/// # Safety
///
/// `ctx` must come from `Arc::into_raw` of an `Arc<UnaryState<T>>`, and this must be the only
/// call for it (the plugin calls `done` exactly once).
unsafe extern "C" fn done_unary<T: DeserializeOwned>(
    ctx: *mut c_void,
    status: u32,
    payload: QmtBytes,
) {
    // SAFETY: `ctx` holds the reference leaked by `begin_unary`; `done` runs once, so this takes
    // that reference back.
    let state = unsafe { Arc::from_raw(ctx.cast::<UnaryState<T>>()) };
    // SAFETY: the plugin passes a buffer valid for this call.
    let bytes = unsafe { payload.as_slice() };
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let result = catch_unwind(AssertUnwindSafe(|| decode_outcome::<T>(status, bytes)))
            .unwrap_or_else(|_| {
                Err(LLMError::PluginError(
                    "host panicked while handling a native plugin result".into(),
                ))
            });
        *lock(&state.result) = Some(result);
        state.waker.wake();
    }));
}

/// The future of one unary call. Dropping it before it completes cancels the call.
struct NativeCall<T> {
    library: &'static LoadedLibrary,
    call_id: CallId,
    state: Arc<UnaryState<T>>,
    finished: bool,
}

impl<T> Future for NativeCall<T> {
    type Output = Result<T, LLMError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let take = |this: &Self| lock(&this.state.result).take();
        if let Some(result) = take(&self) {
            self.finished = true;
            return Poll::Ready(result);
        }
        self.state.waker.register(cx.waker());
        if let Some(result) = take(&self) {
            self.finished = true;
            return Poll::Ready(result);
        }
        Poll::Pending
    }
}

impl<T> NativeCall<T> {
    /// Blocks the calling thread until the call completes, without entering an executor, so it
    /// works from any thread: inside a runtime worker, inside `futures::executor::block_on` or
    /// on a plain thread. The plugin's `done` unparks this thread.
    fn wait_blocking(mut self) -> Result<T, LLMError> {
        struct ThreadWaker(std::thread::Thread);

        impl std::task::Wake for ThreadWaker {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }

            fn wake_by_ref(self: &Arc<Self>) {
                self.0.unpark();
            }
        }

        let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
        loop {
            if let Some(result) = lock(&self.state.result).take() {
                self.finished = true;
                return result;
            }
            self.state.waker.register(&waker);
            if let Some(result) = lock(&self.state.result).take() {
                self.finished = true;
                return result;
            }
            // Spurious unparks are fine: the loop checks the result again.
            std::thread::park();
        }
    }
}

impl<T> Drop for NativeCall<T> {
    fn drop(&mut self) {
        if !self.finished {
            // SAFETY: `cancel` is part of the table; an unknown ID is ignored.
            unsafe { (self.library.table.cancel)(self.call_id.0) };
        }
    }
}

/// Issues a unary call. The request is encoded by `encode` into a buffer that is gone when this
/// returns: the plugin decodes it before `call` returns.
fn begin_unary<T: DeserializeOwned + Send + 'static>(
    library: &'static LoadedLibrary,
    target: u64,
    op: NativeOp,
    size_hint: Option<&AtomicUsize>,
    encode: impl FnOnce(&mut Vec<u8>) -> Result<(), NativeCodecError>,
) -> Result<NativeCall<T>, LLMError> {
    begin_unary_raw(library, target, op as u32, size_hint, encode)
}

/// [`begin_unary`] with a raw operation code, so tests can send one the ABI does not define.
fn begin_unary_raw<T: DeserializeOwned + Send + 'static>(
    library: &'static LoadedLibrary,
    target: u64,
    op: u32,
    size_hint: Option<&AtomicUsize>,
    encode: impl FnOnce(&mut Vec<u8>) -> Result<(), NativeCodecError>,
) -> Result<NativeCall<T>, LLMError> {
    let mut buffer = Vec::with_capacity(size_hint.map_or(0, |hint| {
        hint.load(Ordering::Relaxed).saturating_add(REQUEST_SLACK)
    }));
    encode(&mut buffer)?;
    if let Some(hint) = size_hint {
        hint.store(buffer.len(), Ordering::Relaxed);
    }
    let state = Arc::new(UnaryState::<T> {
        result: Mutex::new(None),
        waker: AtomicWaker::new(),
    });
    let call_id = CallId(NEXT_CALL_ID.fetch_add(1, Ordering::Relaxed));
    let sink = QmtSink {
        ctx: Arc::into_raw(Arc::clone(&state))
            .cast_mut()
            .cast::<c_void>(),
        emit: emit_unexpected,
        done: done_unary::<T>,
    };
    // SAFETY: `buffer` is valid for the call; `sink.ctx` is a leaked `Arc<UnaryState<T>>` that
    // `done_unary::<T>` reclaims; `call` is part of the table.
    unsafe {
        (library.table.call)(target, op, call_id.0, QmtBytes::from_slice(&buffer), sink);
    }
    Ok(NativeCall {
        library,
        call_id,
        state,
        finished: false,
    })
}

// ---- streams ------------------------------------------------------------------------------------------------

#[derive(Default)]
struct StreamQueue {
    items: VecDeque<Result<StreamChunk, LLMError>>,
    paused: bool,
    waker: Option<Waker>,
    /// `done` ran.
    done: bool,
    /// The consumer dropped the stream.
    closed: bool,
    terminal_seen: bool,
    /// An error ended the stream before any chunk was delivered.
    start_error: Option<LLMError>,
}

struct StreamState {
    queue: Mutex<StreamQueue>,
}

impl StreamState {
    /// Releases the queue lock, then wakes the consumer. Waking never runs under the lock, so an
    /// executor that polls inline on wake cannot re-enter the locked queue.
    fn unlock_and_wake(mut queue: MutexGuard<'_, StreamQueue>) {
        let waker = queue.waker.take();
        drop(queue);
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// `emit` of a streamed call: decodes the chunk in place and queues it.
///
/// # Safety
///
/// `ctx` must point at a live `StreamState` (leaked by `begin_stream`), and `item` must be valid
/// for the call.
unsafe extern "C" fn emit_stream(ctx: *mut c_void, item: QmtBytes) -> u32 {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `ctx` stays valid until `done_stream` returns, and `emit` never runs after
        // `done` (plugin contract).
        let state = unsafe { &*ctx.cast::<StreamState>() };
        // SAFETY: the plugin passes a buffer valid for this call.
        let bytes = unsafe { item.as_slice() };
        let decoded = native_abi::decode::<StreamItem>(bytes);
        let mut queue = lock(&state.queue);
        if queue.closed {
            return EmitControl::Stop as u32;
        }
        let control = match decoded {
            Ok(Ok(chunk)) => {
                queue.terminal_seen |= chunk_is_terminal(&chunk);
                queue.items.push_back(Ok(chunk));
                EmitControl::Continue
            }
            Ok(Err(payload)) => {
                queue.items.push_back(Err(LLMError::from_payload(payload)));
                EmitControl::Continue
            }
            Err(err) => {
                queue.items.push_back(Err(LLMError::from(err)));
                EmitControl::Stop
            }
        };
        let control = if control == EmitControl::Continue && queue.items.len() >= STREAM_PAUSE_AT {
            queue.paused = true;
            EmitControl::Pause
        } else {
            control
        };
        StreamState::unlock_and_wake(queue);
        control as u32
    }))
    .unwrap_or(EmitControl::Stop as u32)
}

/// `done` of a streamed call.
///
/// # Safety
///
/// `ctx` must come from `Arc::into_raw` of an `Arc<StreamState>`, and this must be the only call
/// for it.
unsafe extern "C" fn done_stream(ctx: *mut c_void, status: u32, payload: QmtBytes) {
    // SAFETY: `ctx` holds the reference leaked by `begin_stream`; `done` runs once.
    let state = unsafe { Arc::from_raw(ctx.cast::<StreamState>()) };
    // SAFETY: the plugin passes a buffer valid for this call.
    let bytes = unsafe { payload.as_slice() };
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let mut queue = lock(&state.queue);
        let ending = match CallStatus::try_from(status) {
            Ok(CallStatus::Ok) if queue.terminal_seen => None,
            Ok(CallStatus::Ok) => Some(LLMError::PluginError(
                "native plugin stream ended without a terminal chunk".into(),
            )),
            Ok(CallStatus::Cancelled) if queue.closed => None,
            Ok(_) | Err(_) => decode_outcome::<()>(status, bytes).err(),
        };
        if let Some(error) = ending {
            if queue.items.is_empty() {
                queue.start_error = Some(error);
            } else {
                queue.items.push_back(Err(error));
            }
        }
        queue.done = true;
        StreamState::unlock_and_wake(queue);
    }));
}

/// The stream of one streamed chat. Dropping it cancels the plugin's call.
struct NativeStream {
    library: &'static LoadedLibrary,
    call_id: CallId,
    state: Arc<StreamState>,
}

impl Stream for NativeStream {
    type Item = Result<StreamChunk, LLMError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut queue = lock(&self.state.queue);
        if let Some(item) = queue.items.pop_front() {
            let resume = queue.paused && queue.items.len() <= STREAM_RESUME_AT;
            if resume {
                queue.paused = false;
            }
            drop(queue);
            if resume {
                // SAFETY: `resume` is part of the table; an unknown ID is ignored.
                unsafe { (self.library.table.resume)(self.call_id.0) };
            }
            return Poll::Ready(Some(item));
        }
        if let Some(error) = queue.start_error.take() {
            return Poll::Ready(Some(Err(error)));
        }
        if queue.done {
            return Poll::Ready(None);
        }
        queue.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl Drop for NativeStream {
    fn drop(&mut self) {
        let mut queue = lock(&self.state.queue);
        queue.closed = true;
        queue.items.clear();
        let done = queue.done;
        drop(queue);
        if !done {
            // SAFETY: `cancel` is part of the table; an unknown ID is ignored.
            unsafe { (self.library.table.cancel)(self.call_id.0) };
        }
    }
}

/// Resolves when the stream has a first item or has ended.
struct FirstEvent<'a>(&'a StreamState);

impl Future for FirstEvent<'_> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let mut queue = lock(&self.0.queue);
        if !queue.items.is_empty() || queue.done {
            return Poll::Ready(());
        }
        queue.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// Issues a streamed call and waits for its first event, so an error that ends the call before
/// any chunk is returned as the error of `chat_stream` itself, as for an in-process provider.
async fn begin_stream(
    library: &'static LoadedLibrary,
    target: u64,
    size_hint: &AtomicUsize,
    encode: impl FnOnce(&mut Vec<u8>) -> Result<(), NativeCodecError>,
) -> Result<ChatStream, LLMError> {
    let mut buffer = Vec::with_capacity(
        size_hint
            .load(Ordering::Relaxed)
            .saturating_add(REQUEST_SLACK),
    );
    encode(&mut buffer)?;
    size_hint.store(buffer.len(), Ordering::Relaxed);
    let state = Arc::new(StreamState {
        queue: Mutex::new(StreamQueue::default()),
    });
    let call_id = CallId(NEXT_CALL_ID.fetch_add(1, Ordering::Relaxed));
    let sink = QmtSink {
        ctx: Arc::into_raw(Arc::clone(&state))
            .cast_mut()
            .cast::<c_void>(),
        emit: emit_stream,
        done: done_stream,
    };
    // SAFETY: `buffer` is valid for the call; `sink.ctx` is a leaked `Arc<StreamState>` that
    // `done_stream` reclaims; `call` is part of the table.
    unsafe {
        (library.table.call)(
            target,
            NativeOp::ChatStream as u32,
            call_id.0,
            QmtBytes::from_slice(&buffer),
            sink,
        );
    }
    drop(buffer);
    let stream = NativeStream {
        library,
        call_id,
        state,
    };
    FirstEvent(&stream.state).await;
    {
        let mut queue = lock(&stream.state.queue);
        if queue.items.is_empty()
            && let Some(error) = queue.start_error.take()
        {
            return Err(error);
        }
    }
    Ok(Box::pin(stream))
}

// ---- proxies ------------------------------------------------------------------------------------------------

/// A factory backed by a native plugin.
///
/// Dropping the last proxy of a library releases the plugin's factory, and with it what the
/// factory caches (a loaded model, for example). Providers opened from it stay usable.
pub struct NativeFactoryProxy {
    library: &'static LoadedLibrary,
    describe: Describe,
    _factory_ref: FactoryRef,
}

/// One counted reference to the plugin factory of a library.
struct FactoryRef(&'static LoadedLibrary);

impl FactoryRef {
    fn new(library: &'static LoadedLibrary) -> Self {
        library.factory_proxies.fetch_add(1, Ordering::AcqRel);
        Self(library)
    }
}

impl Drop for FactoryRef {
    fn drop(&mut self) {
        if self.0.factory_proxies.fetch_sub(1, Ordering::AcqRel) == 1 {
            // SAFETY: `close` is part of the table. For the factory target it returns once the
            // factory's destructor (and those of providers closed earlier) has run.
            unsafe { (self.0.table.close)(FACTORY_TARGET) };
        }
    }
}

impl NativeFactoryProxy {
    async fn new(library: &'static LoadedLibrary) -> Result<Self, LLMError> {
        let factory_ref = FactoryRef::new(library);
        let describe =
            begin_unary::<Describe>(library, FACTORY_TARGET, NativeOp::Describe, None, |buf| {
                native_abi::encode_into(buf, &())
            })?
            .await?;
        Ok(Self {
            library,
            describe,
            _factory_ref: factory_ref,
        })
    }
}

impl LLMProviderFactory for NativeFactoryProxy {
    fn name(&self) -> &str {
        &self.describe.name
    }

    fn config_schema(&self) -> String {
        self.describe.config_schema.clone()
    }

    fn from_config(&self, cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        // Model loading blocks inside the plugin, as it did when the plugin ran in this thread.
        let open =
            begin_unary::<OpenResult>(self.library, FACTORY_TARGET, NativeOp::Open, None, |buf| {
                native_abi::encode_into(buf, cfg)
            })?
            .wait_blocking()?;
        let handle = ProviderHandle::new(open.provider).ok_or_else(|| {
            LLMError::PluginError("native plugin returned the factory handle for a provider".into())
        })?;
        Ok(Box::new(NativeProviderProxy {
            library: self.library,
            handle,
            capabilities: open.capabilities,
            tools: open.tools,
            tool_servers: open.tool_servers,
            provenance: open.output_provenance,
            last_request_len: AtomicUsize::new(0),
        }))
    }

    fn list_models<'a>(&'a self, cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        let call = begin_unary::<Vec<String>>(
            self.library,
            FACTORY_TARGET,
            NativeOp::ListModels,
            None,
            |buf| native_abi::encode_into(buf, cfg),
        );
        Box::pin(async move { call?.await })
    }

    fn supports_custom_models(&self) -> bool {
        self.describe.supports_custom_models
    }
}

/// A provider backed by a native plugin. Dropping it releases the plugin's provider without
/// waiting for its destructor.
pub struct NativeProviderProxy {
    library: &'static LoadedLibrary,
    handle: ProviderHandle,
    capabilities: ChatCapabilities,
    tools: Option<Vec<Tool>>,
    tool_servers: BTreeMap<String, String>,
    provenance: Option<ChatOutputProvenance>,
    last_request_len: AtomicUsize,
}

impl Drop for NativeProviderProxy {
    fn drop(&mut self) {
        // SAFETY: `close` is part of the table and returns at once.
        unsafe { (self.library.table.close)(self.handle.get()) };
    }
}

impl NativeProviderProxy {
    fn unary<T: DeserializeOwned + Send + 'static>(
        &self,
        op: NativeOp,
        encode: impl FnOnce(&mut Vec<u8>) -> Result<(), NativeCodecError>,
    ) -> Result<NativeCall<T>, LLMError> {
        begin_unary(
            self.library,
            self.handle.get(),
            op,
            Some(&self.last_request_len),
            encode,
        )
    }
}

/// The request of `call`, with options the plugin can decode (see
/// [`ChatCapabilities::options_for_peer`]).
fn chat_request<'a>(
    call: &'a ChatCall<'a>,
    options: &'a crate::chat::GenerationOptions,
) -> ChatRequestRef<'a> {
    ChatRequestRef {
        messages: call.messages,
        tools: call.tools,
        options,
    }
}

#[async_trait]
impl ChatProvider for NativeProviderProxy {
    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        let options = self.capabilities.options_for_peer(call.options);
        let request = chat_request(call, &options);
        self.unary::<ChatOutput>(NativeOp::Chat, |buf| native_abi::encode_into(buf, &request))?
            .await
    }

    async fn chat_stream(&self, call: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
        let options = self.capabilities.options_for_peer(call.options);
        let request = chat_request(call, &options);
        begin_stream(
            self.library,
            self.handle.get(),
            &self.last_request_len,
            |buf| native_abi::encode_into(buf, &request),
        )
        .await
    }

    fn capabilities(&self) -> ChatCapabilities {
        self.capabilities
    }

    fn output_provenance(&self) -> Option<ChatOutputProvenance> {
        self.provenance.clone()
    }
}

#[async_trait]
impl CompletionProvider for NativeProviderProxy {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
        self.unary::<CompletionResponse>(NativeOp::Complete, |buf| {
            native_abi::encode_into(buf, req)
        })?
        .await
    }
}

#[async_trait]
impl EmbeddingProvider for NativeProviderProxy {
    async fn embed(&self, input: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        self.unary::<Vec<Vec<f32>>>(NativeOp::Embed, |buf| native_abi::encode_into(buf, &input))?
            .await
    }
}

#[async_trait]
impl LLMProvider for NativeProviderProxy {
    fn tools(&self) -> Option<&[Tool]> {
        self.tools.as_deref()
    }

    fn tool_server_name(&self, name: &str) -> Option<&str> {
        self.tool_servers.get(name).map(String::as_str)
    }

    async fn call_tool(
        &self,
        name: &str,
        args: serde_json::Value,
    ) -> Result<Vec<ToolResultPart>, LLMError> {
        let request = CallToolRequest {
            name: name.to_string(),
            args,
        };
        self.unary::<Vec<ToolResultPart>>(NativeOp::CallTool, |buf| {
            native_abi::encode_into(buf, &request)
        })?
        .await
    }

    async fn transcribe(&self, req: &SttRequest) -> Result<SttResponse, LLMError> {
        self.unary::<SttResponse>(NativeOp::Transcribe, |buf| {
            native_abi::encode_into(buf, req)
        })?
        .await
    }

    async fn speech(&self, req: &TtsRequest) -> Result<TtsResponse, LLMError> {
        self.unary::<TtsResponse>(NativeOp::Speech, |buf| native_abi::encode_into(buf, req))?
            .await
    }

    fn set_key_resolver(&mut self, _resolver: Arc<dyn auth::ApiKeyResolver>) {}
}

// ---- loader -----------------------------------------------------------------------------------------------

/// Loads native plugin libraries as provider factories.
pub struct NativeLoader;

#[async_trait]
impl PluginLoader for NativeLoader {
    fn supported_type(&self) -> PluginType {
        PluginType::Native
    }

    #[cfg_attr(feature = "tracing", instrument(name = "native_loader.load_plugin", skip_all, fields(plugin = %plugin.file_path.display(), name = %plugin_cfg.name)))]
    async fn load_plugin(
        &self,
        plugin: ProviderPlugin,
        plugin_cfg: &ProviderConfig,
    ) -> Result<Arc<dyn LLMProviderFactory>, LLMError> {
        log::info!(
            "Loading native plugin '{}' from {}",
            plugin_cfg.name,
            plugin.file_path.display()
        );

        let expected_name = plugin_cfg.factory.as_deref().unwrap_or(&plugin_cfg.name);
        self.load_library(
            expected_name,
            &plugin.file_path,
            plugin_cfg.locked,
            plugin_cfg.plugin_api,
        )
        .await
    }
}

impl NativeLoader {
    /// Checks the configured `plugin_api` against the host's ABI version.
    fn validate_descriptor(path: &Path, required_api: Option<u32>) -> Result<(), LLMError> {
        match required_api {
            Some(configured) if configured != NATIVE_PLUGIN_ABI => {
                Err(NativeLoadError::ConfiguredAbi {
                    path: path.to_path_buf(),
                    configured,
                    host: NATIVE_PLUGIN_ABI,
                }
                .into())
            }
            _ => Ok(()),
        }
    }

    async fn load_library(
        &self,
        name: &str,
        path: &Path,
        locked: bool,
        required_api: Option<u32>,
    ) -> Result<Arc<dyn LLMProviderFactory>, LLMError> {
        Self::validate_descriptor(path, required_api)?;
        let library = LoadedLibrary::load(path)?;
        let factory = NativeFactoryProxy::new(library).await?;

        let reported = factory.name();
        if reported != name {
            if locked {
                return Err(LLMError::PluginError(format!(
                    "locked native plugin {} reports factory '{}', expected '{}'",
                    library.path.display(),
                    reported,
                    name
                )));
            }
            log::warn!(
                "Plugin name mismatch in {}: config name is '{}', but plugin reports '{}'. Using config name.",
                library.path.display(),
                name,
                reported
            );
        }
        Ok(Arc::new(factory))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn compile_fixture(dir: &Path, name: &str, source: &str) -> PathBuf {
        let source_path = dir.join(format!("{name}.rs"));
        fs::write(&source_path, source).expect("write native fixture source");
        let library_path = dir.join(format!(
            "{}{}{}",
            std::env::consts::DLL_PREFIX,
            name,
            std::env::consts::DLL_SUFFIX
        ));
        let output = Command::new("rustc")
            .args(["--crate-type", "cdylib", "--edition", "2024"])
            .arg(&source_path)
            .arg("-o")
            .arg(&library_path)
            .output()
            .expect("compile native fixture");
        assert!(
            output.status.success(),
            "fixture compilation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        library_path
    }

    /// Loads a one-file fixture library through the loader.
    fn load_fixture(
        name: &str,
        source: &str,
        required_api: Option<u32>,
    ) -> Result<Arc<dyn LLMProviderFactory>, LLMError> {
        let dir = tempfile::tempdir().expect("fixture tempdir");
        let path = compile_fixture(dir.path(), name, source);
        futures::executor::block_on(NativeLoader.load_library(
            "expected_provider",
            &path,
            false,
            required_api,
        ))
    }

    #[test]
    fn plugin_reports_a_different_abi_version() {
        let error = load_fixture(
            "abi_four_fixture",
            "#[unsafe(no_mangle)] pub extern \"C\" fn querymt_native_plugin_abi() -> u32 { 4 }",
            None,
        )
        .err()
        .expect("a different ABI must fail");
        let message = error.to_string();
        assert!(message.contains("abi_four_fixture"), "{message}");
        assert!(message.contains("reports ABI version 4"), "{message}");
        assert!(message.contains("supports ABI version 3"), "{message}");
    }

    #[test]
    fn library_built_for_the_previous_native_interface_is_rejected() {
        for (name, source) in [
            (
                "previous_api_fixture",
                "#[unsafe(no_mangle)] pub extern \"C\" fn querymt_plugin_api() -> u32 { 2 }",
            ),
            (
                "previous_http_fixture",
                "#[unsafe(no_mangle)] pub extern \"C\" fn plugin_http_factory() -> u32 { 0 }",
            ),
        ] {
            let error = load_fixture(name, source, None)
                .err()
                .expect("the previous interface must be rejected");
            let message = error.to_string();
            assert!(
                message.contains("not a QueryMT native plugin for ABI 3"),
                "{message}"
            );
            assert!(message.contains("Wasm plugin"), "{message}");
        }
        let error = load_fixture("empty_fixture", "", None)
            .err()
            .expect("an empty library must be rejected");
        assert!(error.to_string().contains("querymt_native_plugin_abi"));
    }

    /// The size is read through the table's leading `u32` before a reference to the whole table
    /// exists, so a short table is rejected without reading past it.
    #[test]
    fn a_table_shorter_than_the_host_table_is_rejected() {
        let error = load_fixture(
            "short_table_fixture",
            "#[unsafe(no_mangle)] pub extern \"C\" fn querymt_native_plugin_abi() -> u32 { 3 }\n\
             static TABLE: [u32; 2] = [8, 0];\n\
             #[unsafe(no_mangle)] pub extern \"C\" fn querymt_native_plugin() -> *const u32 { TABLE.as_ptr() }",
            None,
        )
        .err()
        .expect("a short table must be rejected");
        let message = error.to_string();
        assert!(message.contains("function table of 8 bytes"), "{message}");
    }

    #[test]
    fn configured_abi_differs_from_the_host_abi() {
        let error = load_fixture(
            "configured_abi_fixture",
            "#[unsafe(no_mangle)] pub extern \"C\" fn querymt_native_plugin_abi() -> u32 { 3 }",
            Some(2),
        )
        .err()
        .expect("a different configured ABI must fail");
        let message = error.to_string();
        assert!(message.contains("plugin_api 2"), "{message}");
        assert!(message.contains("ABI version 3"), "{message}");
    }
}

#[cfg(all(test, feature = "native-plugin"))]
mod native_table_tests {
    //! Drives the host proxies against a shim linked into the test binary, through
    //! `LoadedLibrary::from_table`. No `dlopen`, so Miri can run them.

    use super::*;
    use crate::chat::{ChatMessage, FinishReason};
    use futures::StreamExt;
    use futures::executor::block_on;
    use std::time::Duration;

    struct MinimalFactory;
    struct MinimalProvider {
        panic_on_capabilities: bool,
    }

    impl LLMProviderFactory for MinimalFactory {
        fn name(&self) -> &str {
            "minimal"
        }

        fn config_schema(&self) -> String {
            "{}".into()
        }

        fn from_config(&self, cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
            Ok(Box::new(MinimalProvider {
                panic_on_capabilities: cfg == "panic_on_capabilities",
            }))
        }

        fn list_models<'a>(&'a self, _cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
            Box::pin(async { Ok(vec!["minimal-model".to_string()]) })
        }
    }

    #[async_trait]
    impl ChatProvider for MinimalProvider {
        async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
            let text = call
                .messages
                .last()
                .map(ChatMessage::text)
                .unwrap_or_default();
            if text == "slow" {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            Ok(ChatOutput::from_projections(
                None,
                Some(format!("echo: {text}")),
                None,
                None,
                Some(FinishReason::Stop),
            ))
        }

        async fn chat_stream(&self, _call: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
            let chunks = vec![
                Ok(StreamChunk::Text("a".into())),
                Ok(StreamChunk::Text("b".into())),
                Ok(StreamChunk::Done {
                    finish_reason: FinishReason::Stop,
                }),
            ];
            Ok(Box::pin(futures::stream::iter(chunks)))
        }

        fn capabilities(&self) -> ChatCapabilities {
            assert!(!self.panic_on_capabilities, "capabilities exploded");
            ChatCapabilities::NONE
        }
    }

    #[async_trait]
    impl CompletionProvider for MinimalProvider {
        async fn complete(&self, _req: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
            Err(LLMError::NotImplemented("complete".into()))
        }
    }

    #[async_trait]
    impl EmbeddingProvider for MinimalProvider {
        async fn embed(&self, _input: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
            Err(LLMError::NotImplemented("embed".into()))
        }
    }

    #[async_trait]
    impl LLMProvider for MinimalProvider {}

    crate::export_native_plugin!(MinimalFactory);

    fn library() -> &'static LoadedLibrary {
        static LIBRARY: OnceLock<&'static LoadedLibrary> = OnceLock::new();
        LIBRARY.get_or_init(|| {
            // SAFETY: `querymt_native_plugin` returns a pointer to a static table.
            let table = unsafe { querymt_native_plugin().as_ref() }.expect("function table");
            LoadedLibrary::from_table(table).expect("init through the table")
        })
    }

    fn provider() -> NativeProviderProxy {
        let open = block_on(
            begin_unary::<OpenResult>(library(), FACTORY_TARGET, NativeOp::Open, None, |buf| {
                native_abi::encode_into(buf, "{}")
            })
            .expect("open call"),
        )
        .expect("open result");
        NativeProviderProxy {
            library: library(),
            handle: ProviderHandle::new(open.provider).expect("handle"),
            capabilities: open.capabilities,
            tools: open.tools,
            tool_servers: open.tool_servers,
            provenance: open.output_provenance,
            last_request_len: AtomicUsize::new(0),
        }
    }

    #[test]
    fn native_table_done_inside_call_is_delivered() {
        let call = begin_unary::<Vec<String>>(
            library(),
            FACTORY_TARGET,
            NativeOp::ListModels,
            None,
            |buf| {
                // Not a MessagePack value: the plugin cannot decode it.
                buf.extend_from_slice(&[0xc1]);
                Ok(())
            },
        )
        .expect("call");
        // The plugin rejects the request inside `call`, so the result is there before any poll.
        assert!(
            lock(&call.state.result).is_some(),
            "done must run before call returns"
        );
        let error = block_on(call).expect_err("an undecodable request fails");
        assert!(
            matches!(&error, LLMError::PluginError(m) if m.contains("ABI 3")),
            "{error}"
        );
    }

    #[test]
    fn native_table_unknown_operation_is_not_implemented() {
        let call =
            begin_unary_raw::<()>(library(), FACTORY_TARGET, 9999, None, |_| Ok(())).expect("call");
        let error = block_on(call).expect_err("an unknown operation fails");
        assert!(matches!(error, LLMError::NotImplemented(_)), "{error}");
    }

    #[test]
    fn native_table_cancel_before_start_ends_cancelled() {
        let provider = provider();
        let messages = vec![ChatMessage::user().text("slow").build()];
        let call = ChatCall::new(&messages);
        let request = chat_request(&call, &call.options);
        let pending = provider
            .unary::<ChatOutput>(NativeOp::Chat, |buf| native_abi::encode_into(buf, &request))
            .expect("call");
        // SAFETY: `cancel` is part of the table; the call ID belongs to this library.
        unsafe { (library().table.cancel)(pending.call_id.0) };
        let error = block_on(pending).expect_err("a cancelled call fails");
        assert!(
            matches!(&error, LLMError::PluginError(m) if m.contains("cancelled")),
            "{error}"
        );
    }

    #[test]
    fn native_table_resume_for_unknown_call_is_ignored() {
        // SAFETY: `resume` and `cancel` are part of the table; unknown IDs are ignored.
        unsafe {
            (library().table.resume)(u64::MAX);
            (library().table.cancel)(u64::MAX);
        }
        let provider = provider();
        let messages = vec![ChatMessage::user().text("still works").build()];
        let output = block_on(provider.chat(&ChatCall::new(&messages))).expect("chat");
        assert_eq!(output.text().as_deref(), Some("echo: still works"));
    }

    #[test]
    fn native_table_chat_and_stream_round_trip() {
        let factory = block_on(NativeFactoryProxy::new(library())).expect("describe");
        assert_eq!(factory.name(), "minimal");
        let models = block_on(factory.list_models("{}")).expect("models");
        assert_eq!(models, vec!["minimal-model".to_string()]);

        let provider = provider();
        let messages = vec![ChatMessage::user().text("hello").build()];
        let call = ChatCall::new(&messages);
        let output = block_on(provider.chat(&call)).expect("chat");
        assert_eq!(output.text().as_deref(), Some("echo: hello"));

        let stream = block_on(provider.chat_stream(&call)).expect("stream");
        let chunks: Vec<_> = block_on(stream.collect::<Vec<_>>());
        let texts: Vec<String> = chunks
            .iter()
            .filter_map(|chunk| match chunk {
                Ok(StreamChunk::Text(text)) => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["a", "b"]);
        assert!(matches!(chunks.last(), Some(Ok(StreamChunk::Done { .. }))));
        assert_eq!(chunks.len(), 3);

        let not_implemented = block_on(provider.embed(vec!["x".into()]));
        assert!(matches!(not_implemented, Err(LLMError::NotImplemented(_))));
    }

    /// A panic outside the provider's own future (here while `OPEN` reads the new provider's
    /// capabilities) is reported as a panic with its message, not as a cancellation.
    #[test]
    fn panic_while_opening_a_provider_is_reported() {
        let factory = block_on(NativeFactoryProxy::new(library())).expect("describe");
        let error = factory
            .from_config("panic_on_capabilities")
            .err()
            .expect("a panicking open fails");
        assert!(
            matches!(&error, LLMError::PluginError(m) if m.contains("capabilities exploded")),
            "{error}"
        );
        assert!(
            factory.from_config("{}").is_ok(),
            "the factory stays usable"
        );
    }

    /// `from_config` is synchronous; a caller inside an executor (here `block_on`) must not
    /// make it enter a second executor.
    #[test]
    fn opening_a_provider_inside_an_executor_does_not_panic() {
        let factory = block_on(NativeFactoryProxy::new(library())).expect("describe");
        let provider = block_on(async { factory.from_config("{}") }).expect("open");
        let messages = vec![ChatMessage::user().text("inside").build()];
        let output = block_on(provider.chat(&ChatCall::new(&messages))).expect("chat");
        assert_eq!(output.text().as_deref(), Some("echo: inside"));
    }
}
