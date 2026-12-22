//! Plugin-side shim of the native plugin ABI: [`export_native_plugin!`].
//!
//! The macro exports `querymt_native_plugin_abi` and `querymt_native_plugin`
//! and points the function table at a generic runtime, [`__private::NativeExport`].
//! That runtime owns:
//!
//! - one multi-thread tokio runtime per library (at most four workers by default),
//! - a registry of provider handles,
//! - the bookkeeping of running calls (cancellation and flow control),
//! - a `log::Log` that forwards records to the host.
//!
//! Plugin authors keep implementing [`LLMProviderFactory`] and
//! [`LLMProvider`](crate::LLMProvider) and only call the macro. Plugins must be
//! built with `panic = "unwind"` (the default): the shim contains panics of
//! provider code and reports them as plugin errors.
#![deny(clippy::undocumented_unsafe_blocks, unsafe_op_in_unsafe_fn)]

/// Exports a factory as a native plugin for ABI [`NATIVE_PLUGIN_ABI`](crate::plugin::NATIVE_PLUGIN_ABI).
///
/// `export_native_plugin!(expr)` evaluates `expr` (a value implementing
/// [`LLMProviderFactory`](crate::plugin::LLMProviderFactory)) when the host
/// initializes the library. When the host drops its last factory proxy, the
/// factory is dropped (so the resources it caches are freed before the process
/// exits); a later factory call evaluates `expr` again.
/// `export_native_plugin!(expr, worker_threads = N)`
/// overrides the default worker count of the plugin's runtime,
/// `min(available_parallelism, 4)`.
///
/// Use it once per cdylib, behind the crate's `native` feature:
///
/// ```ignore
/// #[cfg(feature = "native")]
/// querymt::export_native_plugin!(MyFactory::default());
/// ```
#[macro_export]
macro_rules! export_native_plugin {
    ($factory:expr $(,)?) => {
        $crate::export_native_plugin!(@expand $factory, None);
    };
    ($factory:expr, worker_threads = $workers:expr $(,)?) => {
        $crate::export_native_plugin!(@expand $factory, Some($workers));
    };
    (@expand $factory:expr, $workers:expr) => {
        static __QMT_NATIVE_STATE: $crate::plugin::native_export::__private::State =
            $crate::plugin::native_export::__private::State::new();

        fn __qmt_native_make_factory()
            -> ::std::sync::Arc<dyn $crate::plugin::LLMProviderFactory>
        {
            ::std::sync::Arc::new($factory)
        }

        // Evaluated by `init` inside its panic boundary, like the factory.
        fn __qmt_native_worker_override() -> ::std::option::Option<usize> {
            $workers
        }

        unsafe extern "C" fn __qmt_native_init(
            host: *const $crate::plugin::native_abi::QmtHost,
        ) -> u32 {
            // SAFETY: the host passes a pointer to a live `QmtHost` (or null).
            unsafe {
                $crate::plugin::native_export::__private::init(
                    &__QMT_NATIVE_STATE,
                    host,
                    __qmt_native_make_factory,
                    __qmt_native_worker_override,
                )
            }
        }

        unsafe extern "C" fn __qmt_native_call(
            target: u64,
            op: u32,
            call_id: u64,
            request: $crate::plugin::native_abi::QmtBytes,
            sink: $crate::plugin::native_abi::QmtSink,
        ) {
            // SAFETY: the host upholds the `QmtNativePlugin::call` contract.
            unsafe {
                $crate::plugin::native_export::__private::call(
                    &__QMT_NATIVE_STATE,
                    target,
                    op,
                    call_id,
                    request,
                    sink,
                )
            }
        }

        unsafe extern "C" fn __qmt_native_cancel(call_id: u64) {
            $crate::plugin::native_export::__private::cancel(&__QMT_NATIVE_STATE, call_id)
        }

        unsafe extern "C" fn __qmt_native_resume(call_id: u64) {
            $crate::plugin::native_export::__private::resume(&__QMT_NATIVE_STATE, call_id)
        }

        unsafe extern "C" fn __qmt_native_close(provider: u64) {
            $crate::plugin::native_export::__private::close(&__QMT_NATIVE_STATE, provider)
        }

        unsafe extern "C" fn __qmt_native_set_max_log_level(level: u32) {
            $crate::plugin::native_export::__private::set_max_log_level(level)
        }

        static __QMT_NATIVE_TABLE: $crate::plugin::native_abi::QmtNativePlugin =
            $crate::plugin::native_abi::QmtNativePlugin {
                size: ::std::mem::size_of::<$crate::plugin::native_abi::QmtNativePlugin>()
                    as u32,
                init: __qmt_native_init,
                call: __qmt_native_call,
                cancel: __qmt_native_cancel,
                resume: __qmt_native_resume,
                close: __qmt_native_close,
                set_max_log_level: __qmt_native_set_max_log_level,
            };

        /// Reports the native plugin ABI version this library was built for.
        #[unsafe(no_mangle)]
        pub extern "C" fn querymt_native_plugin_abi() -> u32 {
            $crate::plugin::NATIVE_PLUGIN_ABI
        }

        /// Returns the function table of this native plugin.
        #[unsafe(no_mangle)]
        pub extern "C" fn querymt_native_plugin()
            -> *const $crate::plugin::native_abi::QmtNativePlugin
        {
            &__QMT_NATIVE_TABLE
        }
    };
}

/// Items the [`export_native_plugin!`] expansion refers to. Not a public API.
#[doc(hidden)]
pub mod __private {
    use std::any::Any;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::fmt::Write as _;
    use std::future::Future;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    #[cfg(not(miri))]
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

    use futures::future::BoxFuture;
    use futures::{FutureExt, StreamExt};
    use serde::Serialize;
    use tokio::sync::{Notify, oneshot};

    use crate::chat::ChatCall;
    use crate::error::LLMError;
    use crate::plugin::LLMProviderFactory;
    use crate::plugin::native_abi::{
        self, CallStatus, CallToolRequest, ChatRequestOwned, Describe, EmitControl, NativeOp,
        OpenResult, QmtBytes, QmtHost, QmtSink, StreamItem, decode, encode, encode_into,
    };
    use crate::{LLMProvider, completion::CompletionRequest, stt::SttRequest, tts::TtsRequest};

    type HostLogFn = unsafe extern "C" fn(level: u32, target: QmtBytes, message: QmtBytes);

    /// Upper bound of the default worker count of a plugin runtime.
    const DEFAULT_MAX_WORKERS: usize = 4;

    /// The worker count of the plugin runtime: `override_workers` when set,
    /// otherwise `min(available, 4)`, and never fewer than one.
    #[must_use]
    pub fn worker_count(available: usize, override_workers: Option<usize>) -> usize {
        override_workers
            .unwrap_or_else(|| available.min(DEFAULT_MAX_WORKERS))
            .max(1)
    }

    /// Locks `mutex`, recovering the guard when a panic poisoned it. The shim
    /// holds its locks only for map operations, so the data stays consistent.
    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn panic_message(payload: &(dyn Any + Send)) -> String {
        if let Some(message) = payload.downcast_ref::<&str>() {
            (*message).to_string()
        } else if let Some(message) = payload.downcast_ref::<String>() {
            message.clone()
        } else {
            "unknown panic".to_string()
        }
    }

    // ---- logging ----------------------------------------------------------

    static HOST_LOG: OnceLock<HostLogFn> = OnceLock::new();

    thread_local! {
        static LOG_BUFFER: RefCell<String> = const { RefCell::new(String::new()) };
        /// Set while a record is being forwarded. When host and plugin share one `log`
        /// instance (a shim linked into the host binary, as in the table tests), the host
        /// callback logs through this logger again; the flag drops that nested record
        /// instead of recursing without end.
        static FORWARDING: Cell<bool> = const { Cell::new(false) };
    }

    /// Clears [`FORWARDING`] when the forwarding call returns.
    struct ForwardingGuard;

    impl Drop for ForwardingGuard {
        fn drop(&mut self) {
            FORWARDING.with(|flag| flag.set(false));
        }
    }

    struct ForwardLogger;

    static FORWARD_LOGGER: ForwardLogger = ForwardLogger;

    impl log::Log for ForwardLogger {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            HOST_LOG.get().is_some() && metadata.level() <= log::max_level()
        }

        fn log(&self, record: &log::Record) {
            let Some(host_log) = HOST_LOG.get() else {
                return;
            };
            if record.level() > log::max_level() {
                return;
            }
            if FORWARDING.with(|flag| flag.replace(true)) {
                return;
            }
            let _forwarding = ForwardingGuard;
            let level = record.level() as u32;
            let target = record.target().as_bytes();
            let forward = |message: &str| {
                // SAFETY: `host_log` is the host's log callback, valid for the
                // process lifetime; both buffers outlive the call.
                unsafe {
                    host_log(
                        level,
                        QmtBytes::from_slice(target),
                        QmtBytes::from_slice(message.as_bytes()),
                    );
                }
            };
            if let Some(message) = record.args().as_str() {
                forward(message);
                return;
            }
            LOG_BUFFER.with(|cell| match cell.try_borrow_mut() {
                Ok(mut buffer) => {
                    buffer.clear();
                    if write!(buffer, "{}", record.args()).is_ok() {
                        forward(&buffer);
                    }
                }
                // A `Display` impl logged while formatting: use a fresh buffer.
                Err(_) => forward(&record.args().to_string()),
            });
        }

        fn flush(&self) {}
    }

    fn level_filter(level: u32) -> log::LevelFilter {
        match level {
            0 => log::LevelFilter::Off,
            1 => log::LevelFilter::Error,
            2 => log::LevelFilter::Warn,
            3 => log::LevelFilter::Info,
            4 => log::LevelFilter::Debug,
            _ => log::LevelFilter::Trace,
        }
    }

    /// Sets the highest log level the plugin forwards.
    pub fn set_max_log_level(level: u32) {
        let _ = catch_unwind(|| log::set_max_level(level_filter(level)));
    }

    // ---- sink -------------------------------------------------------------

    /// Wraps the host's sink so that `done` runs exactly once and `emit` and
    /// `done` never run concurrently or after completion.
    struct SinkHandle {
        sink: QmtSink,
        finished: Mutex<bool>,
    }

    impl SinkHandle {
        fn new(sink: QmtSink) -> Self {
            Self {
                sink,
                finished: Mutex::new(false),
            }
        }

        /// Delivers one stream item; `Stop` when the call already completed.
        fn emit(&self, item: &[u8]) -> EmitControl {
            let finished = lock(&self.finished);
            if *finished {
                return EmitControl::Stop;
            }
            // SAFETY: `ctx` stays valid until `done` returns, and `done` has not
            // run (checked under the lock, which `done` also takes).
            let code = unsafe { (self.sink.emit)(self.sink.ctx, QmtBytes::from_slice(item)) };
            // An unknown code from the host is treated as a request to stop.
            EmitControl::try_from(code).unwrap_or(EmitControl::Stop)
        }

        /// Completes the call. Later calls do nothing.
        fn done(&self, status: CallStatus, payload: &[u8]) {
            let mut finished = lock(&self.finished);
            if *finished {
                return;
            }
            *finished = true;
            // SAFETY: `ctx` is valid until this callback returns; the flag makes
            // this the only call.
            unsafe {
                (self.sink.done)(self.sink.ctx, status as u32, QmtBytes::from_slice(payload));
            }
        }
    }

    // ---- calls ------------------------------------------------------------

    /// How a call ended.
    enum Finish {
        Ok(Vec<u8>),
        Error(LLMError),
        Panic(String),
        Cancelled,
    }

    struct CallControl {
        cancel: Option<oneshot::Sender<()>>,
        resume: Arc<Notify>,
        /// Set by `cancel`: releasing the factory waits until the cancelled job has ended and
        /// released what it held.
        drain: Option<PendingDrop>,
    }

    /// A provider opened by the factory. Sized, so its last owner can take it out of the `Arc`
    /// and hand its destructor to the blocking pool.
    struct ProviderBox(Box<dyn LLMProvider>);

    impl std::ops::Deref for ProviderBox {
        type Target = dyn LLMProvider;

        fn deref(&self) -> &Self::Target {
            &*self.0
        }
    }

    /// Drops `owner`. When it was the provider's last owner, the destructor runs on the
    /// blocking pool, counted in [`Shared::pending_drops`] until it has finished. Returns at
    /// once.
    fn release_provider(
        handle: &tokio::runtime::Handle,
        shared: &Arc<Shared>,
        owner: Arc<ProviderBox>,
    ) {
        if let Some(provider) = Arc::into_inner(owner) {
            let pending = PendingDrop::new(shared);
            drop(handle.spawn_blocking(move || {
                let _pending = pending;
                drop(provider);
            }));
        }
    }

    /// The provider a running job uses. Dropping it releases the provider with
    /// [`release_provider`], so a job that outlives `close` of its handle neither destroys the
    /// provider on a runtime worker nor escapes the factory release.
    struct ProviderLease {
        provider: Option<Arc<ProviderBox>>,
        shared: Arc<Shared>,
        handle: tokio::runtime::Handle,
    }

    impl std::ops::Deref for ProviderLease {
        type Target = ProviderBox;

        fn deref(&self) -> &Self::Target {
            self.provider
                .as_deref()
                .expect("the provider is present until drop")
        }
    }

    impl Drop for ProviderLease {
        fn drop(&mut self) {
            if let Some(provider) = self.provider.take() {
                release_provider(&self.handle, &self.shared, provider);
            }
        }
    }

    /// Shared plugin state, owned by an `Arc` so tasks can outlive a `call`.
    struct Shared {
        /// The factory, or `None` after the host released it with `close(FACTORY_TARGET)`.
        /// The next factory call creates a new one with `make_factory`.
        factory: Mutex<Option<Arc<dyn LLMProviderFactory>>>,
        make_factory: fn() -> Arc<dyn LLMProviderFactory>,
        providers: Mutex<HashMap<u64, Arc<ProviderBox>>>,
        next_handle: AtomicU64,
        calls: Mutex<HashMap<u64, CallControl>>,
        /// Provider destructors handed to the blocking pool that have not finished yet, plus
        /// cancelled calls that have not ended yet. Releasing the factory waits for them.
        pending_drops: Mutex<usize>,
        drops_finished: Condvar,
    }

    impl Shared {
        /// The current factory, created again if the host released the previous one.
        fn factory(&self) -> Arc<dyn LLMProviderFactory> {
            Arc::clone(lock(&self.factory).get_or_insert_with(self.make_factory))
        }
    }

    /// Counts one provider destructor or cancelled call in [`Shared::pending_drops`] until it is
    /// dropped, also when the destructor panics.
    struct PendingDrop(Arc<Shared>);

    impl PendingDrop {
        fn new(shared: &Arc<Shared>) -> Self {
            *lock(&shared.pending_drops) += 1;
            Self(Arc::clone(shared))
        }
    }

    impl Drop for PendingDrop {
        fn drop(&mut self) {
            let mut pending = lock(&self.0.pending_drops);
            *pending -= 1;
            if *pending == 0 {
                self.0.drops_finished.notify_all();
            }
        }
    }

    /// Ends a call from a task that is dropped before its normal exit.
    struct DoneGuard {
        shared: Arc<Shared>,
        call_id: u64,
        sink: Arc<SinkHandle>,
    }

    impl DoneGuard {
        fn finish(&self, outcome: Finish) {
            // Dropping the control releases its drain count; the job has already been dropped.
            let control = lock(&self.shared.calls).remove(&self.call_id);
            drop(control);
            match outcome {
                Finish::Ok(bytes) => self.sink.done(CallStatus::Ok, &bytes),
                Finish::Error(error) => match encode(&error.to_payload()) {
                    Ok(bytes) => self.sink.done(CallStatus::Error, &bytes),
                    Err(err) => self
                        .sink
                        .done(CallStatus::Panic, err.to_string().as_bytes()),
                },
                Finish::Panic(message) => self.sink.done(CallStatus::Panic, message.as_bytes()),
                Finish::Cancelled => self.sink.done(CallStatus::Cancelled, &[]),
            }
        }
    }

    impl Drop for DoneGuard {
        fn drop(&mut self) {
            // No-op when `finish` already ran; otherwise the task was dropped
            // (runtime shutdown) and the host still needs its completion.
            self.finish(Finish::Cancelled);
        }
    }

    /// The runtime state of one plugin library.
    pub struct NativeExport {
        handle: tokio::runtime::Handle,
        shared: Arc<Shared>,
        // Keeps the runtime alive; it is never dropped (the library is never unloaded).
        _runtime: Option<tokio::runtime::Runtime>,
    }

    /// Holder of the [`NativeExport`] of one library, created by `init`.
    pub struct State(OnceLock<NativeExport>);

    impl State {
        /// An uninitialized state.
        #[must_use]
        pub const fn new() -> Self {
            Self(OnceLock::new())
        }
    }

    impl Default for State {
        fn default() -> Self {
            Self::new()
        }
    }

    fn build_runtime(
        name: &str,
        workers: usize,
    ) -> Result<(tokio::runtime::Handle, Option<tokio::runtime::Runtime>), std::io::Error> {
        #[cfg(not(miri))]
        {
            let name = name.to_string();
            let counter = AtomicUsize::new(0);
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(workers)
                .enable_all()
                .thread_name_fn(move || {
                    format!("qmt-{name}-{}", counter.fetch_add(1, Ordering::Relaxed))
                })
                .build()?;
            Ok((runtime.handle().clone(), Some(runtime)))
        }
        #[cfg(miri)]
        {
            // Miri runs small payloads: one thread drives a current-thread runtime.
            // Only the time driver is enabled: the I/O driver needs `kqueue`/`epoll`,
            // which Miri does not provide on every host, and no provider under Miri
            // opens a socket.
            let _ = workers;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()?;
            let handle = runtime.handle().clone();
            std::thread::Builder::new()
                .name(format!("qmt-{name}-0"))
                .spawn(move || runtime.block_on(std::future::pending::<()>()))?;
            Ok((handle, None))
        }
    }

    /// `QmtNativePlugin::init`.
    ///
    /// # Safety
    ///
    /// `host` must be null or point at a live `QmtHost` for the call.
    pub unsafe fn init(
        state: &'static State,
        host: *const QmtHost,
        make_factory: fn() -> Arc<dyn LLMProviderFactory>,
        worker_override: fn() -> Option<usize>,
    ) -> u32 {
        // SAFETY: the caller guarantees `host` is null or valid for this call.
        let host = unsafe { host.as_ref() };
        catch_unwind(AssertUnwindSafe(|| {
            let Some(host) = host else {
                return 1;
            };
            if (host.size as usize) < std::mem::size_of::<QmtHost>() {
                return 2;
            }
            if state.0.get().is_some() {
                return 0;
            }
            let _ = HOST_LOG.set(host.log);
            let _ = log::set_logger(&FORWARD_LOGGER);
            log::set_max_level(level_filter(host.max_log_level));

            let factory = make_factory();
            let available = std::thread::available_parallelism().map_or(1, usize::from);
            let workers = worker_count(available, worker_override());
            let Ok((handle, runtime)) = build_runtime(factory.name(), workers) else {
                return 3;
            };
            let export = NativeExport {
                handle,
                shared: Arc::new(Shared {
                    factory: Mutex::new(Some(factory)),
                    make_factory,
                    providers: Mutex::new(HashMap::new()),
                    next_handle: AtomicU64::new(1),
                    calls: Mutex::new(HashMap::new()),
                    pending_drops: Mutex::new(0),
                    drops_finished: Condvar::new(),
                }),
                _runtime: runtime,
            };
            let _ = state.0.set(export);
            0
        }))
        .unwrap_or(4)
    }

    /// `QmtNativePlugin::call`.
    ///
    /// # Safety
    ///
    /// `request` must be valid for the duration of the call and `sink` must
    /// satisfy the `QmtSink` contract.
    pub unsafe fn call(
        state: &'static State,
        target: u64,
        op: u32,
        call_id: u64,
        request: QmtBytes,
        sink: QmtSink,
    ) {
        let sink = Arc::new(SinkHandle::new(sink));
        // SAFETY: the caller guarantees `request` is valid for this call.
        let request = unsafe { request.as_slice() };
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            begin_call(state, target, op, call_id, request, &sink)
        }));
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(error)) => finish_now(&sink, Finish::Error(error)),
            Err(payload) => finish_now(&sink, Finish::Panic(panic_message(&*payload))),
        }
    }

    /// Completes a call that never got a task.
    fn finish_now(sink: &SinkHandle, outcome: Finish) {
        match outcome {
            Finish::Error(error) => match encode(&error.to_payload()) {
                Ok(bytes) => sink.done(CallStatus::Error, &bytes),
                Err(err) => sink.done(CallStatus::Panic, err.to_string().as_bytes()),
            },
            Finish::Panic(message) => sink.done(CallStatus::Panic, message.as_bytes()),
            Finish::Cancelled => sink.done(CallStatus::Cancelled, &[]),
            Finish::Ok(bytes) => sink.done(CallStatus::Ok, &bytes),
        }
    }

    fn begin_call(
        state: &State,
        target: u64,
        op: u32,
        call_id: u64,
        request: &[u8],
        sink: &Arc<SinkHandle>,
    ) -> Result<(), LLMError> {
        let export = state
            .0
            .get()
            .ok_or_else(|| LLMError::PluginError("native plugin is not initialized".into()))?;
        let op = NativeOp::try_from(op).map_err(|err| LLMError::NotImplemented(err.to_string()))?;
        let resume = Arc::new(Notify::new());
        let shared = Arc::clone(&export.shared);
        let job: BoxFuture<'static, Finish> = if target == native_abi::FACTORY_TARGET {
            factory_job(&shared, op, request)?
        } else {
            let provider = lock(&shared.providers)
                .get(&target)
                .cloned()
                .ok_or_else(|| {
                    LLMError::InvalidRequest(format!("unknown native provider handle {target}"))
                })?;
            let provider = ProviderLease {
                provider: Some(provider),
                shared: Arc::clone(&shared),
                handle: export.handle.clone(),
            };
            provider_job(provider, op, request, Arc::clone(sink), Arc::clone(&resume))?
        };

        let (cancel_tx, cancel_rx) = oneshot::channel();
        // The control entry exists before the task can run, so an early `cancel` is not lost.
        lock(&shared.calls).insert(
            call_id,
            CallControl {
                cancel: Some(cancel_tx),
                resume,
                drain: None,
            },
        );
        let guard = DoneGuard {
            shared,
            call_id,
            sink: Arc::clone(sink),
        };
        // Every job is contained as a whole, so a panic outside the provider's own future
        // (encoding a result, reading an opened provider's tools) is reported as `PANIC` and
        // not as a cancellation by the guard.
        let job = AssertUnwindSafe(job).catch_unwind().map(|outcome| {
            outcome.unwrap_or_else(|payload| Finish::Panic(panic_message(&*payload)))
        });
        export.handle.spawn(async move {
            let mut job = job;
            let cancelled = async {
                if cancel_rx.await.is_err() {
                    std::future::pending::<()>().await;
                }
            };
            let outcome = tokio::select! {
                biased;
                () = cancelled => Finish::Cancelled,
                outcome = &mut job => outcome,
            };
            // Release the provider (or factory) the job holds before the call ends, so a
            // factory release waiting on this cancelled call also covers that release.
            drop(job);
            guard.finish(outcome);
        });
        Ok(())
    }

    /// Runs a unary provider future, containing panics and encoding the result.
    fn unary<T, F>(future: F) -> BoxFuture<'static, Finish>
    where
        T: Serialize,
        F: Future<Output = Result<T, LLMError>> + Send + 'static,
    {
        async move {
            match AssertUnwindSafe(future).catch_unwind().await {
                Ok(Ok(value)) => match encode(&value) {
                    Ok(bytes) => Finish::Ok(bytes),
                    Err(err) => Finish::Error(err.into()),
                },
                Ok(Err(error)) => Finish::Error(error),
                Err(payload) => Finish::Panic(panic_message(&*payload)),
            }
        }
        .boxed()
    }

    fn decode_request<'a, T: serde::Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, LLMError> {
        decode(bytes).map_err(LLMError::from)
    }

    fn factory_job(
        shared: &Arc<Shared>,
        op: NativeOp,
        request: &[u8],
    ) -> Result<BoxFuture<'static, Finish>, LLMError> {
        let factory = shared.factory();
        match op {
            NativeOp::Describe => Ok(unary(async move {
                Ok(Describe {
                    name: factory.name().to_string(),
                    config_schema: factory.config_schema(),
                    supports_custom_models: factory.supports_custom_models(),
                })
            })),
            NativeOp::ListModels => {
                let cfg: String = decode_request(request)?;
                Ok(unary(async move { factory.list_models(&cfg).await }))
            }
            NativeOp::Open => {
                let cfg: String = decode_request(request)?;
                let shared = Arc::clone(shared);
                Ok(async move {
                    let blocking = tokio::task::spawn_blocking(move || {
                        catch_unwind(AssertUnwindSafe(|| factory.from_config(&cfg)))
                    });
                    let provider = match blocking.await {
                        Ok(Ok(Ok(provider))) => provider,
                        Ok(Ok(Err(error))) => return Finish::Error(error),
                        Ok(Err(payload)) => return Finish::Panic(panic_message(&*payload)),
                        Err(join) => return Finish::Panic(join.to_string()),
                    };
                    let provider = Arc::new(ProviderBox(provider));
                    let tools = provider.tools().map(<[crate::chat::Tool]>::to_vec);
                    let tool_servers = tools
                        .iter()
                        .flatten()
                        .filter_map(|tool| {
                            provider
                                .tool_server_name(&tool.function.name)
                                .map(|server| (tool.function.name.clone(), server.to_string()))
                        })
                        .collect();
                    let handle = shared.next_handle.fetch_add(1, Ordering::Relaxed);
                    let result = OpenResult {
                        provider: handle,
                        // This shim decodes every effort level, whatever the provider says.
                        capabilities: provider.capabilities().with_reasoning_effort_none(),
                        tools,
                        tool_servers,
                        output_provenance: provider.output_provenance(),
                    };
                    let encoded = match encode(&result) {
                        Ok(bytes) => bytes,
                        Err(err) => return Finish::Error(err.into()),
                    };
                    lock(&shared.providers).insert(handle, provider);
                    Finish::Ok(encoded)
                }
                .boxed())
            }
            other => Err(LLMError::NotImplemented(format!(
                "operation {other:?} is not a factory operation"
            ))),
        }
    }

    fn provider_job(
        provider: ProviderLease,
        op: NativeOp,
        request: &[u8],
        sink: Arc<SinkHandle>,
        resume: Arc<Notify>,
    ) -> Result<BoxFuture<'static, Finish>, LLMError> {
        match op {
            NativeOp::Chat => {
                let req: ChatRequestOwned = decode_request(request)?;
                Ok(unary(async move {
                    let call = ChatCall::new(&req.messages)
                        .maybe_tools(req.tools.as_deref())
                        .options(req.options);
                    provider.chat(&call).await
                }))
            }
            NativeOp::ChatStream => {
                let req: ChatRequestOwned = decode_request(request)?;
                Ok(stream_job(provider, req, sink, resume))
            }
            NativeOp::Complete => {
                let req: CompletionRequest = decode_request(request)?;
                Ok(unary(async move {
                    crate::completion::CompletionProvider::complete(&**provider, &req).await
                }))
            }
            NativeOp::Embed => {
                let input: Vec<String> = decode_request(request)?;
                Ok(unary(async move {
                    crate::embedding::EmbeddingProvider::embed(&**provider, input).await
                }))
            }
            NativeOp::Transcribe => {
                let req: SttRequest = decode_request(request)?;
                Ok(unary(async move { provider.transcribe(&req).await }))
            }
            NativeOp::Speech => {
                let req: TtsRequest = decode_request(request)?;
                Ok(unary(async move { provider.speech(&req).await }))
            }
            NativeOp::CallTool => {
                let req: CallToolRequest = decode_request(request)?;
                Ok(unary(async move {
                    provider.call_tool(&req.name, req.args).await
                }))
            }
            other => Err(LLMError::NotImplemented(format!(
                "operation {other:?} is not a provider operation"
            ))),
        }
    }

    fn stream_job(
        provider: ProviderLease,
        req: ChatRequestOwned,
        sink: Arc<SinkHandle>,
        resume: Arc<Notify>,
    ) -> BoxFuture<'static, Finish> {
        async move {
            let call = ChatCall::new(&req.messages)
                .maybe_tools(req.tools.as_deref())
                .options(req.options);
            let started = AssertUnwindSafe(provider.chat_stream(&call))
                .catch_unwind()
                .await;
            let mut stream = match started {
                Ok(Ok(stream)) => stream,
                Ok(Err(error)) => return Finish::Error(error),
                Err(payload) => return Finish::Panic(panic_message(&*payload)),
            };
            let mut buffer = Vec::new();
            loop {
                let next = match AssertUnwindSafe(stream.next()).catch_unwind().await {
                    Ok(next) => next,
                    Err(payload) => return Finish::Panic(panic_message(&*payload)),
                };
                let Some(item) = next else {
                    return Finish::Ok(Vec::new());
                };
                let item: StreamItem = item.map_err(|error| error.to_payload());
                if let Err(err) = encode_into(&mut buffer, &item) {
                    return Finish::Error(err.into());
                }
                match sink.emit(&buffer) {
                    EmitControl::Continue => {}
                    EmitControl::Stop => return Finish::Cancelled,
                    // Do not poll the provider's stream until the host resumes us.
                    EmitControl::Pause => resume.notified().await,
                }
            }
        }
        .boxed()
    }

    /// `QmtNativePlugin::cancel`.
    pub fn cancel(state: &State, call_id: u64) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let Some(export) = state.0.get() else {
                return;
            };
            let mut calls = lock(&export.shared.calls);
            if let Some(control) = calls.get_mut(&call_id)
                && let Some(sender) = control.cancel.take()
            {
                // The entry exists until the job has been dropped, so a factory release
                // waits for the cancelled job and the provider it may be the last owner of.
                control.drain = Some(PendingDrop::new(&export.shared));
                let _ = sender.send(());
            }
        }));
    }

    /// `QmtNativePlugin::resume`.
    pub fn resume(state: &State, call_id: u64) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let Some(export) = state.0.get() else {
                return;
            };
            let notify = lock(&export.shared.calls)
                .get(&call_id)
                .map(|control| Arc::clone(&control.resume));
            if let Some(notify) = notify {
                notify.notify_one();
            }
        }));
    }

    /// `QmtNativePlugin::close`.
    ///
    /// For a provider handle: releases the provider on the plugin runtime without waiting for
    /// its destructor.
    ///
    /// For [`native_abi::FACTORY_TARGET`]: releases the factory. It waits until the calls
    /// cancelled earlier have ended and the destructors of the providers closed earlier (also
    /// those a cancelled call held last) have finished, drops the factory on the plugin runtime
    /// and returns once that destructor has finished. Calls the host still consumes are not
    /// waited for; a provider they keep alive is destroyed when they end. The host calls it when it drops its last
    /// factory proxy, so resources the factory owns (a model cache, for example) are freed
    /// before the process exits, as they were when the host owned the factory.
    pub fn close(state: &State, target: u64) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let Some(export) = state.0.get() else {
                return;
            };
            if target == native_abi::FACTORY_TARGET {
                release_factory(export);
                return;
            }
            let removed = lock(&export.shared.providers).remove(&target);
            if let Some(removed) = removed {
                release_provider(&export.handle, &export.shared, removed);
            }
        }));
    }

    /// Drops the factory after the pending provider destructors, and waits for it.
    fn release_factory(export: &NativeExport) {
        let shared = &export.shared;
        drop(
            shared
                .drops_finished
                .wait_while(lock(&shared.pending_drops), |pending| *pending > 0)
                .unwrap_or_else(PoisonError::into_inner),
        );
        let Some(factory) = lock(&shared.factory).take() else {
            return;
        };
        // The destructor runs on the plugin runtime, like a provider's, where
        // `Handle::current()` works.
        let (released_tx, released_rx) = std::sync::mpsc::sync_channel::<()>(1);
        drop(export.handle.spawn_blocking(move || {
            drop(factory);
            let _ = released_tx.send(());
        }));
        // Also returns when the destructor panicked: the sender is dropped while unwinding.
        let _ = released_rx.recv();
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn default_worker_count_is_capped_at_four() {
            assert_eq!(worker_count(1, None), 1);
            assert_eq!(worker_count(4, None), 4);
            assert_eq!(worker_count(16, None), 4);
            assert_eq!(worker_count(16, Some(8)), 8);
            assert_eq!(worker_count(2, Some(0)), 1);
        }
    }
}
