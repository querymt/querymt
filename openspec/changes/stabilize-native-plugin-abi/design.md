# Design

## Context

See proposal.md (Why) for the motivation. The current state:

- **Loader.** `crates/querymt/src/plugin/host/native.rs` `NativeLoader::load_library`:
  - opens the library with `libloading`;
  - checks `querymt_plugin_api() == NATIVE_PLUGIN_API` (2) in `NativeLoader::validate_descriptor`;
  - takes a `Box<dyn LLMProviderFactory>` from `plugin_factory` (type `FactoryCtor`), or a `Box<dyn HTTPLLMProviderFactory>` from `plugin_http_factory` (`HTTPFactoryCtor`, `crates/querymt/src/plugin/http.rs`);
  - wraps it in `NativeFactoryWrapper`, which holds an `Arc<Library>`.

  From then on every call is a Rust vtable call on plugin-built types. Neither providers created by `from_config` nor their futures and streams keep the library alive.
- **Plugin side.** `crates/providers/{llama-cpp,mrs,izwi}` each hand-write the exports `querymt_plugin_api`, `plugin_factory` and `plugin_init_logging`, using `#[allow(improper_ctypes_definitions)]`. Logging is bridged by `crates/querymt/src/plugin/plugin_log.rs` `init_from_host`.
  - Each plugin works around its separate tokio copy differently: izwi keeps a private runtime (`crates/providers/izwi/src/provider.rs` `IzwiProvider::izwi_rt`), and mrs falls back to building one (`crates/providers/mrs/src/model.rs` `MistralRSFactory::from_config`).
  - llama-cpp's `CompletionProvider::complete` (`crates/providers/llama-cpp/src/provider.rs`) generates inline and blocks the polling thread.
- **HTTP providers.** All 14 export `plugin_http_factory` under their `native` feature, for example `crates/providers/anthropic/src/factory.rs`.
- **Serialization.** Every type that crosses the provider surface already has serde implementations:
  - `ChatMessage` (custom, `crates/querymt/src/chat/mod.rs`);
  - `Tool`, `GenerationOptions`, `ChatCapabilities`, `StreamChunk`;
  - `ChatOutput`, `ChatOutputProvenance` (`chat/output.rs`), `StructuredStreamEvent` (`chat/streaming.rs`);
  - `CompletionRequest`/`CompletionResponse`, `SttRequest`/`SttResponse`, `TtsRequest`/`TtsResponse`;
  - `ToolResultPart` (custom deserializer in `chat/migration.rs`).

  Errors convert losslessly through `LLMError::to_payload` / `LLMError::from_payload` (`crates/querymt/src/error.rs`). The mesh already sends these types as MessagePack (`crates/querymt-remote/src/provider_protocol.rs`, `rmp_serde::to_vec_named`).
- **OCI.** `crates/querymt/src/plugin/host/oci.rs` `OciDownloader::pull_and_extract`:
  - returns a cached artifact (`load_from_cache`) before any network access when one exists;
  - otherwise selects the platform manifest from an image index, reads its annotations into `ProviderPlugin::annotations`, and only then downloads the layer (`extract_file_and_content`).

  `oci_client::Reference::try_from` turns an untagged reference into `:latest`. `PluginRegistry::load_and_process_plugin` (`crates/querymt/src/plugin/host/mod.rs`) checks locked entries using `expected_scalar_feature`.
- **Cache.** `pull_and_extract` stores a downloaded plugin file under its manifest digest and writes the cache metadata for the reference last. A pull that fails earlier leaves an existing cache entry untouched.
- **Channels.** `stable*` tags follow releases and `latest*` tags follow `main`. The Wasm provider index has the same two channels: `crates/querymt-utils/src/providers.rs` reads `stable.json` on a release host and `latest.json` otherwise. The docs use `:latest` in every example.
- **Extism.** The Wasm plugin interface (`crates/querymt-extism-macros/src/lib.rs` `impl_extism_http_plugin!`) only hosts HTTP-shaped providers: every operation builds an HTTP request that the host sends. It encodes payloads as JSON, with base64 for audio.
- **CI.**
  - `.github/actions/native-publish/action.yml` pushes `<version>-<os>-<arch>-<feature>` plus the unversioned `<os>-<arch>-<feature>`, with `mt.query.plugin.api=2` hardcoded.
  - `.github/workflows/native-create-manifests.yml` writes `<version>-<feature>`, `<version>`, `<alias>-<feature>` and `<alias>`, where the alias is `stable` for tag builds and `latest` otherwise.
  - `.github/workflows/publish-providers.yml` does the same for Wasm and writes the provider index: `stable.json` (`:stable` references) and `<version>.json` on tag builds, `latest.json` (`:latest` references) otherwise.
  - Version tags come from `cargo pkgid`, so `main` builds overwrite them. The workspace version is the next release (`0.6.0` while the newest release is `v0.5.2`), so today's `0.6.0*` tags are `main` builds.
  - `.github/workflows/lint.yml` (`hakari` job) fails when `crates/workspace-hack` is out of date.

## Goals / Non-Goals

**Goals:**
- A boundary on which compiler, allocator, std and runtime differences cannot cause undefined behavior. The worst outcome of a mismatch is a clean error.
- Plugin authors keep writing ordinary `LLMProviderFactory` / `LLMProvider` impls; the boundary code is generated.
- The interface overhead stays well below model time. The benchmark shows it, split into serialization cost and channel cost.
- Host memory per stream is bounded.
- CI cannot overwrite a release's artifacts. The `stable*` and `latest*` aliases keep their meaning, and a reference is pulled as written.

**Non-Goals (design-level, in addition to proposal.md):**
- Zero-copy payloads. Each crossing encodes once and decodes once into owned values. There is no intermediate byte copy.
- A generic out-of-process transport. The byte protocol is shaped so it can be piped later, but no pipe transport is built.
- Hot reload of native libraries.
- Backpressure into a provider's own producer thread. llama-cpp's generation thread keeps its unbounded channel; flow control stops the shim from pulling from it.

## Decisions

### 1. Boundary shape: one versioned C table, opaque handles, bytes in, callbacks out

A plugin exports two symbols:

```rust
#[unsafe(no_mangle)] extern "C" fn querymt_native_plugin_abi() -> u32;                    // == NATIVE_PLUGIN_ABI (3)
#[unsafe(no_mangle)] extern "C" fn querymt_native_plugin() -> *const QmtNativePluginV3;   // static table
```

All boundary types live in a new module `crates/querymt/src/plugin/native_abi.rs`, compiled with `native` or `native-plugin`. Each is `#[repr(C)]` and built only from integers, pointers and `extern "C"` function pointers:

```rust
#[repr(C)] pub struct QmtBytes { pub ptr: *const u8, pub len: usize }   // borrowed for the call only
#[repr(C)] pub struct QmtSink {
    pub ctx:  *mut c_void,
    pub emit: unsafe extern "C" fn(ctx: *mut c_void, item: QmtBytes) -> u32,               // 0 = continue, 1 = stop, 2 = pause
    pub done: unsafe extern "C" fn(ctx: *mut c_void, status: u32, payload: QmtBytes),       // exactly once
}
#[repr(C)] pub struct QmtHostV3 {
    pub size: u32, pub max_log_level: u32,
    pub log: unsafe extern "C" fn(level: u32, target: QmtBytes, message: QmtBytes),
}
#[repr(C)] pub struct QmtNativePluginV3 {
    pub size: u32,
    pub init:   unsafe extern "C" fn(host: *const QmtHostV3) -> u32,
    pub call:   unsafe extern "C" fn(target: u64, op: u32, call_id: u64, request: QmtBytes, sink: QmtSink),
    pub cancel: unsafe extern "C" fn(call_id: u64),
    pub resume: unsafe extern "C" fn(call_id: u64),
    pub close:  unsafe extern "C" fn(provider: u64),
    pub set_max_log_level: unsafe extern "C" fn(level: u32),
}
```

- **Targets.** `target = 0` means the factory. Other targets are provider handles that the plugin assigned in the `OPEN` result. Handles are plain `u64`s from a plugin-side registry, the same model as `crates/querymt-mobile-ffi`.
- **Operations** (`u32` codes): `DESCRIBE`, `LIST_MODELS`, `OPEN` (factory); `CHAT`, `CHAT_STREAM`, `COMPLETE`, `EMBED`, `TRANSCRIBE`, `SPEECH`, `CALL_TOOL` (provider). An unknown code completes with `NotImplemented`.
- **Status codes for `done`.**
  - `OK`: payload is the operation's result.
  - `ERROR`: payload is `LLMErrorPayload`.
  - `PANIC`: payload is the panic message as UTF-8, mapped to `LLMError::PluginError`.
  - `CANCELLED`: empty payload.
- **Return codes of `emit`.**
  - `0`: continue.
  - `1`: stop. The plugin cancels the call.
  - `2`: pause. The item was accepted. The plugin delivers no further item for this call until the host calls `resume(call_id)`. `cancel` still applies while paused.
- **Codes are `u32` on the wire and enums in Rust.** `native_abi.rs` defines `NativeOp`, `CallStatus` and `EmitControl` with `TryFrom<u32>`. A `#[repr(u32)]` enum is never read directly from the other side, because an out-of-range value would be undefined behavior. The Rust code on both sides uses the `#[repr(transparent)]` newtypes `CallId(u64)` and `ProviderHandle(NonZeroU64)`, so a call ID cannot be passed where a handle is expected.
- **Memory ownership never crosses.** Every `QmtBytes` is borrowed only for the duration of the call or callback that receives it. Each side decodes what it keeps into its own values, so no free function exists and allocators never meet. `QmtBytes::as_slice` returns an empty slice for a null pointer with length 0.
- **The sink context is owned by the plugin until `done` returns.** The callback contract:
  - `done` is called exactly once on every path, including cancellation and panic. The plugin never touches `ctx` afterwards.
  - `done` may be called before `call` returns, for example when the request cannot be decoded. The host therefore builds the call state before it calls `call`.
  - `emit` and `done` are never called concurrently for one sink.
  - Callbacks may run on any plugin thread. Host callbacks are thread-safe, never block, and never unwind (§4).
- **Layout guards.** `const` assertions in `native_abi.rs` pin the size of each `#[repr(C)]` struct in pointer and `u32` units. A field added by accident fails the build.

**Alternatives considered:**
- *Keep trait objects and add a build fingerprint* (the cordis-rs legacy loader). This turns corruption into an error but still requires the same rustc. Rejected: it fails the "regardless of rustc" goal.
- *`abi_stable` with `async-ffi`.* It needs FFI mirrors of every chat type, and JSON values would cross as strings anyway. Async fits poorly. Rejected as the most work for no gain over bytes.
- *Plugin returns allocated buffers plus a `free` function.* Rejected: callbacks with borrowed buffers make ownership trivial and fit streaming naturally.
- *One exported symbol per operation.* Rejected: a single `call(op)` keeps the table stable when operations are added; a new operation needs only a new code.
- *An unbounded stream with no `pause`/`resume`.* Simpler, but host memory grows without limit when a consumer stalls. Adding flow control later would be an ABI bump, so it is part of ABI 3. Rejected.
- *`emit` blocks until the host has room.* Rejected: it would park a plugin runtime worker inside a host callback.

### 2. Payload encoding: MessagePack with named fields, the same serde types as other transports

Payloads are `rmp_serde` encodings with named fields of the existing serde types. The decoder is `rmp_serde::from_slice`, which borrows from the input.

- **Named fields** keep the existing serde attributes working: `skip_serializing_if`, `flatten`, internally tagged enums, and the field-count contract of `ChatMessage`'s custom serializer. The mesh already relies on these with the same codec.
- **Request wrappers.** These live in `native_abi.rs`. Host-side request types borrow, so the host serializes without cloning the history, and the plugin decodes into owned mirrors:
  - `ChatRequestRef<'a> { messages: &'a [ChatMessage], tools: Option<&'a [Tool]>, options: &'a GenerationOptions }`, decoded into `ChatRequestOwned`.
  - `OpenResult { provider: u64, capabilities: ChatCapabilities, tools: Option<Vec<Tool>>, tool_servers: BTreeMap<String, String>, output_provenance: Option<ChatOutputProvenance> }`.
  - `Describe { name, config_schema, supports_custom_models }`.
  - `StreamItem = Result<StreamChunk, LLMErrorPayload>`.
- **Binary fields.** `MediaSource::Inline::data` (`chat/output.rs`), `SttRequest::audio`, `TtsResponse::audio` and `VoiceConfig::Clone::reference_audio` (`stt/mod.rs`, `tts/mod.rs`) get `#[serde(with = "serde_bytes")]`. MessagePack then writes them as `bin` (one memcpy, no per-byte overhead) instead of an array of integers.
  - **JSON output is unchanged:** `serde_json` writes bytes as a number array, exactly as for `Vec<u8>`. Extism payloads and stored session history keep their shape.
  - **BREAKING for the mesh wire.** `MediaSource` and `VoiceConfig` are internally tagged enums (`#[serde(tag = "type")]`). serde decodes those through a buffered value, and a peer built before this change cannot read `bin` from that buffer into a plain `Vec<u8>`. Such a peer fails to decode inline media and cloned-voice audio sent by a new peer. No negotiation or fallback is added: all peers of a mesh upgrade together.
  - New peers decode both forms. Test `tagged_enum_bytes_round_trip_through_msgpack` proves the `bin` form for both enums.
- **No intermediate byte copy.**
  - *Host to plugin.* The host encodes the request into one buffer. `call` decodes it from the borrowed bytes before returning.
  - *Plugin to host.* The plugin encodes a chunk or result into one buffer. The host's `emit` and `done` decode it from the borrowed bytes inside the callback and hand on the typed value. Decoding therefore runs on a plugin thread, not on a host executor thread.
- **Buffers.**
  - The host sizes the request buffer from the size of the previous request on the same provider (kept in an `AtomicUsize`) plus slack. Histories grow from turn to turn, so this avoids regrowing the buffer.
  - A stream task in the plugin keeps one encode buffer and clears it for every chunk.

**Alternatives:**
- *JSON (the Extism codec).* Simpler, but binary audio and images become 3-4x larger number arrays, and text escaping costs on every chunk. The `codec` benchmark group measures the difference.
- *bincode/postcard.* Faster, but they don't support `flatten`, internally tagged enums or `skip_serializing_if`, which the chat types depend on.
- *Copy the bytes in the callback and decode on the host task* (the earlier draft). Rejected: one more allocation and memcpy per chunk, and decode work on the host executor.

### 3. Plugin shim: `export_native_plugin!` behind `querymt/native-plugin`

New module `crates/querymt/src/plugin/native_export.rs` (feature `native-plugin` = `tokio`, `dep:rmp-serde`; `tokio` without `dep:` because other features already name the optional dependency that way, see DEV-1). `export_native_plugin!(expr)` expands to the two `#[unsafe(no_mangle)]` exports and a static `QmtNativePluginV3` whose function pointers go to a generic runtime, `NativeExport`. Helper items that the macro needs sit in a `#[doc(hidden)] pub mod __private`, and the macro refers to them through `$crate`.

- **Runtime.** `init` builds one multi-thread tokio runtime per library, with threads named `qmt-<factory>-N`. It has `min(available_parallelism, 4)` workers. `export_native_plugin!(expr, worker_threads = N)` overrides the count. Every provider operation runs as a task on that runtime, so `tokio::spawn` and `Handle::current()` work. izwi's and mrs's fallback paths become dead code but are left in place (Non-goal).
- **Logging.** `init` installs a `log::Log` that forwards through `QmtHostV3::log` and calls `log::set_max_level` with the host's level. `set_max_log_level` calls `log::set_max_level` again. This replaces `plugin_log.rs`.
  - Target and message cross as borrowed `QmtBytes`; no `CString` is built.
  - The message is formatted with `write!` into a thread-local `String` that is reused. A message without arguments (`Arguments::as_str`) is passed without formatting.
- **Call bookkeeping.** One `Mutex<HashMap<CallId, CallControl>>`, where `CallControl` holds a cancel sender (`tokio::sync::oneshot`) and a resume `Arc<Notify>`.
  - `call` decodes the request synchronously. On a decode failure it calls `done(ERROR)` and returns; nothing is registered.
  - It inserts the `CallControl` under the lock **before** it spawns the task. A `cancel` that arrives before the task first runs is therefore not lost.
  - The task runs `select! { biased; cancel => CANCELLED, work => outcome }`, where `work` is `AssertUnwindSafe(fut).catch_unwind()` over the whole job, so a panic outside the provider's own future (encoding a result, reading an opened provider's tools or capabilities) is also reported as `PANIC`. It then removes its entry and calls `done` once. This single exit is what keeps `done` exactly-once.
  - A `DoneGuard` owned by the task is the backstop: if the task is dropped without reaching the exit, the guard removes the entry and sends `CANCELLED`.
  - `cancel(call_id)` and `resume(call_id)` for an unknown ID do nothing.
  - Cancelling drops the provider's future or stream, and with it the provider's channel receiver, so llama-cpp's producer thread sees `unbounded_send` fail (`generation.rs`) and stops.
  - `emit` returning `1` takes the same path as `cancel`.
- **Flow control.** After `emit` returns `2`, the stream task waits for the resume `Notify` inside the same `select!` as cancellation, and does not poll the provider's stream meanwhile. `resume` calls `notify_one`, which stores a permit when the task has not started waiting yet.
- **Panics.** Every `extern "C"` entry point wraps its synchronous part in `std::panic::catch_unwind`. Unwinding out of `extern "C"` would abort the host.
  - Panics inside provider futures and stream polls are caught by `catch_unwind` on the task and reported as `PANIC` with the payload text.
  - Panics on threads the provider spawns itself are outside the shim. See Risks.
- **Provider registry.** `OPEN` calls `LLMProviderFactory::from_config` inside `spawn_blocking`, because model loads block. It stores `Arc<dyn LLMProvider>` under a new handle and returns `OpenResult`. In-flight tasks hold their own `Arc`, so closing never invalidates a running call.
- **`close`.** It removes the entry and moves the `Arc` into `spawn_blocking(drop)` on the plugin runtime, then returns. A provider's destructor (freeing a model, stopping an engine) thus never runs on the host thread that dropped the proxy, and it runs inside the plugin runtime, where `Handle::current()` works.
- **Locks.** The shim's mutexes are held only for map operations, never across `.await` or provider code. Because the shim catches panics, a lock can be poisoned; the shim recovers the guard (`PoisonError::into_inner`) instead of unwrapping.

The three native crates replace their hand-written exports with `querymt::export_native_plugin!(LlamaCppFactory { … })` (likewise mrs and izwi), and their `native` features enable `querymt/native-plugin`.

**Alternatives considered:**
- *Record the task's `AbortHandle` after spawning* (the earlier draft). Rejected: on a multi-thread runtime the task can finish and remove its entry before `call` inserts it, which leaves a stale entry for good.
- *A default runtime with one worker per CPU.* Rejected: three loaded plugins on a 16-core machine would start 48 workers that mostly idle.

### 4. Host side: library registry, factory and provider proxies

`crates/querymt/src/plugin/host/native.rs` is rewritten.

- **`NativeLibraries`.** A process-global `OnceLock<Mutex<HashMap<PathBuf, &'static LoadedLibrary>>>` keyed by the canonical path.
  - The first load runs the handshake: `querymt_native_plugin_abi`, then `querymt_native_plugin`, then a `size` check, then `init`. It then leaks the `Library` with `Box::leak` and caches it.
  - Later loads of the same path reuse the entry without calling `init` again (spec: "Same library configured twice").
  - If `querymt_native_plugin_abi` is missing, the loader probes for `querymt_plugin_api`, `plugin_factory` and `plugin_http_factory` without calling them, only to choose the error message.
  - `LoadedLibrary::from_table(&'static QmtNativePluginV3)` (`pub(crate)`, compiled only under `cfg(test)` because nothing else calls it) builds an entry from a table without `dlopen`. Unit tests use it to drive the host proxies against a shim linked into the test binary; that is what lets Miri check the `unsafe` code (§9).
- **Configured ABI.** The check against the configured `plugin_api` keeps the existing `NativeLoader::validate_descriptor` semantics, with `NATIVE_PLUGIN_ABI` (3) replacing `NATIVE_PLUGIN_API`.
- **Errors.** Load failures are a private `thiserror` enum, `NativeLoadError`, with one variant per cause (ABI mismatch, missing symbol, old interface, table size, `init` failure). It converts into `LLMError::PluginError` at the `PluginLoader` boundary. Messages start lowercase and have no trailing punctuation.
- **`NativeFactoryProxy: LLMProviderFactory`.**
  - Caches the `DESCRIBE` result for `name`, `config_schema` and `supports_custom_models`.
  - `list_models` is an async call.
  - `from_config` is synchronous in the trait. It runs a call and waits on a `std::sync::mpsc` receiver, the same blocking profile as today's in-library model load.
  - `as_http` returns `None`. The locked factory-name check compares `DESCRIBE.name`.
- **`NativeProviderProxy`** implements `ChatProvider`, `CompletionProvider`, `EmbeddingProvider` and `LLMProvider`.
  - `tools`, `tool_server_name`, `capabilities` and `output_provenance` answer from `OpenResult`.
  - `set_key_resolver` stays the default no-op.
  - `Drop` calls `close`, which returns at once (§3).
- **Call IDs.** One process-global `AtomicU64` (`Ordering::Relaxed`; it is only a counter). `cancel` and `resume` take no target, so an ID must be unique across every proxy of a library.
- **Calls.** Each call builds an `Arc<CallState<T>>` before calling `call`, and passes `Arc::into_raw` as the sink context.
  - `emit::<T>` and `done::<T>` are generic `extern "C"` trampolines. They borrow the state through the raw pointer, decode `T` from the borrowed bytes and store the typed value. `done` then rebuilds the `Arc` and drops it.
  - A unary call stores its result in a one-shot slot and wakes the waiting future.
  - A stream uses `Mutex<StreamQueue>`: a `VecDeque` of decoded items, a `paused` flag and the consumer's waker. `emit` pushes and returns `2` once the queue holds 1024 items. `poll_next` pops; when the stream is paused and 256 or fewer items remain, it clears the flag, releases the lock and calls `resume(call_id)`.
  - `chat_stream` resolves once the plugin has delivered a first item or ended the call (DEV-5). An error that ends the call before any chunk is the `Err` of `chat_stream` itself, as for an in-process provider; any later error is a stream item.
  - The returned future or stream calls `cancel(call_id)` on `Drop` before completion.
  - No host thread ever blocks on an async call, which covers the scenario "Slow plugin call does not block the host executor".
- **Host callbacks never unwind.** `emit`, `done` and the log callback wrap their bodies in `catch_unwind`. On a panic, `emit` returns `1`, `done` stores `LLMError::PluginError`, and the log callback drops the record.
- **Log level after load.** `set_plugin_max_log_level(level: log::LevelFilter)` in `plugin/host/native.rs` stores the level and calls `set_max_log_level` on every loaded library. A library loaded later starts with the stored level, or with `log::max_level()` when none was set.
- **Unsafe code.** `QmtSink` gets a documented `unsafe impl Send`: `ctx` points at an `Arc<CallState<T>>`, which is `Send + Sync`.

```mermaid
sequenceDiagram
    participant H as Host task
    participant P as NativeProviderProxy
    participant S as Plugin shim (own runtime)
    participant L as Provider impl
    H->>P: chat_stream(call)
    P->>S: call(handle, CHAT_STREAM, id, bytes, sink)
    S-->>P: returns after decoding the request
    S->>L: chat_stream(decoded call) on plugin runtime
    loop each chunk
        L-->>S: StreamChunk
        S->>P: emit(ctx, bytes) -> 0 (decoded in the callback)
        P-->>H: poll_next -> chunk
    end
    opt 1024 chunks undelivered
        S->>P: emit(ctx, bytes) -> 2
        Note over S: waits, does not poll the provider stream
        H->>P: poll_next until 256 remain
        P->>S: resume(id)
    end
    alt host drops the stream early
        H->>P: drop
        P->>S: cancel(id)
        S->>L: drop provider stream
        S->>P: done(ctx, CANCELLED)
    else normal end
        S->>P: done(ctx, OK)
        P-->>H: None
    end
```

### 5. ABI version policy and drift guard

- `NATIVE_PLUGIN_ABI: u32 = 3` lives in `crates/querymt/src/plugin/mod.rs` and replaces `NATIVE_PLUGIN_API`. Host and plugin must match exactly.
- **When to bump:** whenever the table, an operation, status or `emit` code, or the meaning of any payload changes so that an existing peer can no longer decode it. A new optional field (`#[serde(default, skip_serializing_if…)]`) does not require a bump.
- **Drift guard:** test `native_wire_encoding_snapshot` in `native_abi.rs` encodes a fixed set of representative requests, results, chunks and errors. It compares them with a checked-in hex snapshot (`crates/querymt/src/plugin/testdata/native_wire_v3.txt`). Any encoding change fails the test, forcing an explicit decision: update the snapshot, and bump the ABI if peers can no longer decode. The fixtures use JSON objects with at most one key, so the snapshot does not depend on whether `serde_json/preserve_order` is enabled.
- **A missed bump fails cleanly.** If a bump is missed, a decode failure becomes `LLMError::PluginError("native plugin payload decode failed (ABI 3): …")`. It is never undefined behavior.

### 6. Removing the old surface

Removed from `querymt::plugin`:
- `FactoryCtor`, `HTTPFactoryCtor`, `LogCallbackFn`, `PluginInitLoggingFn`;
- the `plugin_log` module and `NATIVE_PLUGIN_API`;
- `NativeFactoryWrapper`.

The 14 HTTP providers drop their `plugin_http_factory` export. Their `native` feature stays, because `test-providers.yml` uses it for static-link tests. Docs rewritten: `docs/docs/plugins/interface_spec.md` and `development.md` (native section: the macro; HTTP providers: Wasm or static).

### 7. OCI: ABI check before download, stale cache and failed updates

- **References are pulled as written.** No tag is derived from the host's version or from `features`, and a reference without a tag keeps meaning `latest`. `PluginRegistry`, `qmt update` and `update_all_plugins` (`crates/agent-runtime/src/plugin_update.rs`) keep passing the configured `path`.
- **ABI check.** A new function `check_native_manifest_abi(annotations: &BTreeMap<String, String>) -> Result<(), AbiMismatch>` in `oci.rs`. `pull_and_extract` calls it for `PluginType::Native` after selecting `image_manifest` and before `extract_file_and_content`. Wasm is skipped.
- **Mismatch error.** `AbiMismatch` is a `thiserror` type. It carries the reference, the artifact's ABI or its absence, the host's ABI, and the release tag for the host's version.
  - The tag is `<registry>/<repository>:<version>-<feature>`. `<version>` is the major, minor and patch of `querymt`'s `CARGO_PKG_VERSION`. `<feature>` is the artifact's `mt.query.plugin.feature` annotation; without it the tag is `<registry>/<repository>:<version>`.
  - `querymt` and the plugin crates share the workspace version, and the publish fails when a release tag differs from it (§8). The named tag is therefore the plugin of the host's own release, with the host's ABI.
  - The message says to update the host or to pin that tag. On a host built from `main` before its version is released, the tag does not exist yet; updating the host is then the way out.
  - No build script is needed for this.
- **Stale cache.** `pull_and_extract` applies the same check to `CacheMetadata::annotations` before it takes the cache-hit path. On a mismatch it skips the cache and pulls as if nothing were cached. When that pull fails, the error carries the cached artifact's mismatch.
- **Failed updates.** A cache entry is one metadata file per reference plus the plugin file stored under its manifest digest. The check runs before the download, the download before the file is stored, and the metadata is written last. A failure at any of these steps therefore leaves the previous entry as it was, and the next load uses it.
- **Testing without a registry.** `OciDownloader` has no plain-HTTP or mock-registry mode. Two small functions make the decisions testable:
  - `artifact_from_cache_or_registry(plugin_type, cached_annotations, load_cached, pull)`, which receives the cache load and the pull as closures. Unit tests prove that a cached artifact for another ABI is never loaded, that the pulled artifact is the result when the pull succeeds, and that the error names the cached ABI when the pull fails.
  - `store_pulled_artifact(cache_path, metadata_path, manifest_digest, plugin_type, annotations, fetch)`, which runs the check, the download (the `fetch` closure), the store and the metadata write in that order. Unit tests prove that an incompatible manifest returns the error without ever calling `fetch`, and that a failed check or a failed `fetch` leaves an existing cache entry byte-identical and loadable. `pull_and_extract` passes `extract_file_and_content` as the closure.

```mermaid
flowchart TD
    A["oci:// reference, pulled as written"] --> Q{"cached, and not an update?"}
    Q -- "yes, ABI 3 or Wasm" --> U[use cache]
    Q -- "yes, other ABI" --> P
    Q -- no --> P[pull manifest]
    P --> I{"native manifest?"}
    I -- no --> N[download, Extism loader]
    I -- yes --> J{"mt.query.plugin.api == 3?"}
    J -- yes --> M[download, store, then NativeLoader handshake]
    J -- no --> K["error naming the tag to pin; nothing downloaded, cache entry untouched"]
```

### 8. Publishing: one tag script, channels from the git ref

A new script `scripts/release/plugin-tags.sh <channel> <version> <sha> <kind> [<feature> [<os> <arch>]]` prints the tags to write. `channel` is `release` for a `v*` tag build and `main` otherwise. It is used by `native-publish/action.yml` (per-platform push), `native-create-manifests.yml` (index tags, signing, validation) and `publish-providers.yml` (Wasm push and signing).

- **`release`:** `<version>`, `<version>-<feature>` and `<version>-<os>-<arch>-<feature>` for native, plus `stable` and `stable-<feature>`. Wasm: `<version>` and `stable`.
- **`main`:** `<version>-dev.<sha7>`, `<version>-dev.<sha7>-<feature>` and `<version>-dev.<sha7>-<os>-<arch>-<feature>` for native, plus `latest` and `latest-<feature>`. Wasm: `<version>-dev.<sha7>` and `latest`.
- **The aliases keep their meaning.** `stable*` is the newest release and `latest*` the newest `main` build, as today. What changes is that `main` builds stop writing the plain version tags.
- **Version check:** `plugin-tags.sh --check-release-ref <ref-name> <version>` fails unless `ref-name == v<version>`, and runs before any push on tag builds.
- **Retired tags:** the unversioned per-platform tag (`<os>-<arch>-<feature>`), which both channels overwrote.
- **ABI annotation:** a second new script, `scripts/release/native-plugin-abi.sh`, reads `pub const NATIVE_PLUGIN_ABI: u32 = N;` from `crates/querymt/src/plugin/mod.rs`. It fails if the constant is absent. Its output feeds `mt.query.plugin.api`.
- **Revision annotation:** `mt.query.plugin.revision` is `${GITHUB_SHA}`.
- **Signing:** `native-create-manifests.yml` signs every tag `plugin-tags.sh` lists, then runs `cosign verify` on each as a final step.
- **Provider index** (`publish-providers.yml` `publish-providers-json`): unchanged. `stable.json` keeps referencing `:stable`, `latest.json` keeps referencing `:latest`, and `<version>.json` keeps referencing `:<version>`, which now stays on the release.
- **Tests:** both scripts get cases in `scripts/release/test-release-scripts.sh`, which `release.yml` and `nightly.yml` already run. That script also gains a check that the three workflow files take their tags from `plugin-tags.sh` and no longer build one from the crate version themselves.

### 9. Fixture crate, integration tests and benchmark

New workspace member `crates/native-plugin-fixture` (package `querymt-native-plugin-fixture`, `publish = false`, `crate-type = ["cdylib", "rlib"]`).

- **Exports.** It exports a `FixtureFactory` through `export_native_plugin!`, and the same factory statically through `create_factory()` for the in-process path. Its provider is deterministic and driven by the request:
  - echo chat and structured output (reasoning, function-call items, opaque fields);
  - `stream:N[:BYTES]`, `panic`, `panic_after:N`, `sleep:MS`, `spawn` (awaits a `tokio::spawn`ed task), `rate_limited:SECS` and `log:LEVEL[:TARGET]`;
  - `stats`, which returns the fixture's counters: `init` calls, calls in flight, chunks produced, cancellations observed, providers released, and runtime worker count;
  - STT reports `<len>:<checksum>` of the audio it received (`SttResponse` carries only text, and the 16 MiB case must not pay for hex-encoding; DEV-3); TTS returns patterned bytes for `audio:N`; a chat request echoes the bytes of an inline attachment, and a speech request those of a cloned voice;
  - `embed` is not implemented;
  - config keys `slow_drop_ms` (the provider's destructor sleeps) and `provenance` (the provider states an output provenance).
- **Build evidence.** `build.rs` records `rustc -V` as `FIXTURE_RUSTC`, the optimization level as `FIXTURE_OPT_LEVEL`, and whether the encoded `RUSTFLAGS` contain `randomize-layout` as `FIXTURE_RANDOMIZED_LAYOUT`. `stats` returns all three. One build-time value thus serves both the cdylib and the test binary, each built by its own compiler.
- **Locating the library.** Tests and benchmark find the cdylib with `tests/support/mod.rs` `fixture_library()`: it uses `QMT_NATIVE_FIXTURE_PATH` when set, otherwise runs `cargo build -p querymt-native-plugin-fixture --lib --message-format=json` and picks the `cdylib` artifact. It adds `--release` when the caller itself is optimized, so the benchmark gets an optimized plugin.
- **Tests.**
  - Integration tests: `tests/native_abi.rs`. nextest runs each test in its own process, so tests that install a capturing `log::Log` do not interfere.
  - Host handshake edge cases (wrong ABI, old interface): unit tests in `plugin/host/native.rs`, compiling one-line `rustc` fixtures as the current tests there do.
  - Table-level tests (`native_table_*`) in `plugin/host/native.rs`: a minimal factory exported with the macro inside the test module, driven through `LoadedLibrary::from_table`. They cover the callback contract without `dlopen`.
- **Benchmark paths.** Case definitions, payload builders and the equality check live in `src/bench_support.rs` (compiled only with the `bench-support` feature), so tests can assert the case list and the equality check without running timings.
  - `in_process`: the provider from `create_factory()`, called directly.
  - `codec_only`: `CodecOnlyProvider`, a wrapper around that provider that encodes and decodes every request, result and chunk with the `native_abi` helpers. It adds no thread hop and no FFI call.
  - `native`: the cdylib through `PluginRegistry` and `NativeLoader`.

  `codec_only` minus `in_process` is the serialization cost. `native` minus `codec_only` is the channel cost: the FFI calls, the hop to the plugin runtime and the wake-ups.
- **Benchmark target.** `benches/native_abi.rs`: criterion 0.8 with `async_tokio`, `harness = false`. The groups and cases are those of the `native-plugin-benchmarks` spec.
  - Payloads are built once outside the timed closure (`Workload::prepare`) and borrowed by every iteration (`iter`, `iter_custom` for `call_return`), so no 16 MiB payload is cloned per iteration (DEV-4).
  - Inputs and results pass through `std::hint::black_box`.
  - Throughput is reported with `Throughput::Elements` (chunks, calls) and `Throughput::Bytes` (bandwidth, history, codec).
  - The 16 MiB, `chunks_100000` and `streams_16` cases use a smaller sample size and a longer measurement time.
  - `call_return` polls the call's future once with a no-op waker and times that poll.
  - The `codec` group needs no plugin: it calls the `native_abi` helpers and `serde_json` directly. The JSON side base64-encodes binary data, as the Extism interface does.
- **Profile.** The benchmark uses the default `bench` profile, which inherits `release`: the profile the published plugins are built with. The workspace `release` profile is not changed. Adding LTO only for the benchmark would report numbers that no shipped plugin has.
- **Optimized plugin only.** Before timing, the benchmark and the report read `FIXTURE_OPT_LEVEL` through `stats` and stop with an error when it is `0`. The nextest runs of the cases time nothing, so they accept a debug plugin.
- **Report.** `examples/native_abi_report.rs` (`required-features = ["bench-support"]`) runs the `latency`, `history`, `call_return` and `bandwidth` cases, sorts the per-call times and prints p50, p90, p99 and maximum, plus MiB/s, as Markdown tables. criterion reports mean and median only; the report adds the tail.
- **CI job `native-abi`** (in `.github/workflows/test-querymt.yml`, which also triggers on `crates/native-plugin-fixture/**`):
  - fixture tests;
  - `cargo bench … -- --test`;
  - the cross-compiler check: install stable and beta, build the fixture with `cargo +beta build --release`, then run the ignored `plugin_built_with_a_different_compiler_release` test under stable with `QMT_NATIVE_FIXTURE_PATH` set. The test asserts that the plugin's `FIXTURE_RUSTC` differs from the host's, so it fails instead of passing trivially if both ever resolve to the same compiler;
  - the layout check: build the fixture with nightly and `RUSTFLAGS=-Zrandomize-layout` into its own target directory, then run the ignored `plugin_built_with_randomized_type_layout` test under stable. The test asserts `FIXTURE_RANDOMIZED_LAYOUT`. Stable and beta usually lay types out alike; this build does not.
- **CI job `native-abi-miri`** (same workflow): `cargo +nightly miri nextest run -p querymt --no-default-features --features native,native-plugin -E 'test(/native_table_/)'`. Miri cannot `dlopen`, which is why these tests go through `LoadedLibrary::from_table`. Under `cfg(miri)` the shim builds a current-thread runtime driven by one thread, and the tests use small payloads.

### 10. Code rules for the new code

The new modules follow the repository's rust-skills rules. The ones that shape this design:

- **Unsafe.**
  - Every `unsafe` block has a `// SAFETY:` comment and every `unsafe fn` a `# Safety` section.
  - Blocks cover only the operation that needs them.
  - Exports use `#[unsafe(no_mangle)]`.
  - `native_abi.rs`, `native_export.rs` and `host/native.rs` set `#![deny(clippy::undocumented_unsafe_blocks, unsafe_op_in_unsafe_fn)]`.
- **Types.** Newtypes for IDs, enums with `TryFrom<u32>` for codes, `OciRef` instead of a string for a parsed reference.
- **Errors.** `thiserror` enums inside the modules, converted to `LLMError` at the trait boundary. No `unwrap` in non-test code; `expect` only for invariants.
- **Async.** No lock across `.await`, `spawn_blocking` for blocking provider work, a bounded stream queue, cooperative cancellation.
- **Docs.** `//!` module docs on the three modules; `///` on every public item, with `# Errors` on fallible ones.
- **Tests.** Named after their scenarios; integration tests in `tests/`; the benchmark uses criterion and `black_box`.

Deliberate deviations:

- **`panic = "abort"`** is not used for plugins: the shim needs unwinding to contain panics.
- **`async fn` in traits.** `LLMProvider` and its supertraits keep `async_trait`, because they are used as `dyn`.
- **`tracing` over `log`.** Only `log` records cross the boundary (proposal Non-goals). Host code keeps its `#[instrument]` spans under the existing `tracing` feature.
- **Acronym casing.** Existing names (`LLMProvider`, `HTTPLLMProviderFactory`) stay. New names follow the rule.

### Affected builds

- **`wasm32-wasip1` provider plugins:** new code is gated behind `native` / `native-plugin`, which Wasm builds never enable. `serde_bytes` (crate-local, `default-features = false` plus `std`) builds for wasm.
- **Python:** `querymt-py` enables `querymt/desktop`, so it gets the new loader with no API change. `querymt-agent-py` is unaffected.
- **Mobile:** `querymt-mobile-ffi` enables `runtime` only, so it is unaffected.
- **Source changes outside `querymt`:** one parse test for `plugin_api` in `querymt-agent-runtime` (`profile_host.rs`). `querymt-cli` and `querymt-agent` only recompile.
- **New dependencies:** `rmp-serde = "1.3"` (crate-local, optional, enabled by `native` and `native-plugin`); `serde_bytes = "0.11"` (crate-local, always on, already in `Cargo.lock`); `criterion = "0.8"` (dev-dependency of the fixture only).
- **`crates/workspace-hack`:** regenerated with `cargo hakari generate` and `cargo hakari manage-deps` after the new crate and dependencies are added, as the `hakari` lint job requires.

## Risks / Trade-offs

- **[Each call re-encodes the whole history]** → It is an encode plus a decode, linear in history size. The `history` and `call_return` groups quantify it. Model prompt processing dominates by orders of magnitude; if the benchmark says otherwise, a provider-side history cache can be added as an ABI bump.
- **[Request decode runs on the host thread that issues the call]** → `call` decodes before it returns. The `call_return` group measures that time; see "Benchmark-driven decisions" for the rule that moves large requests off the host thread.
- **[Old mesh peers cannot decode inline media or cloned-voice audio]** → Accepted (user decision: no backward compatibility). Called out as **BREAKING** in `CHANGELOG.md`. All peers of a mesh upgrade together.
- **[Panics on threads the provider spawns itself]** (for example llama-cpp's generation thread) are not caught by the shim → The stream ends when the sender is dropped. The stream proxy reports `PluginError("native plugin stream ended without a terminal chunk")` when `done(OK)` arrives without a terminal chunk ever having been emitted. Providers keep their existing behavior; no host abort.
- **[A plugin built with `panic = "abort"`]** gets no panic containment → No workspace profile used for plugins sets it. Plugin docs state that `panic = "unwind"` (the default) is required.
- **[A host built with `panic = "abort"`]** aborts on a panic in a host callback instead of containing it → That is defined behavior, not memory corruption. The only workspace profiles with `panic = "abort"` are `release-gpui*`, and `querymt-gpui` does not load native plugins.
- **[A ggml `abort()` still kills the host]** → Out of scope (proposal Non-goals). The byte protocol keeps an out-of-process transport possible.
- **[Flow control stops at the shim]** → A provider that produces into its own unbounded channel (llama-cpp) keeps buffering inside the plugin while the stream is paused. Host memory is bounded; plugin memory for such a provider is as today.
- **[A blocking provider call cannot be cancelled]** (llama-cpp `complete`) → Unchanged from today. Cancellation takes effect at the provider's next `.await`.
- **[`from_config` blocks the calling thread]** → Unchanged from today: model loading already blocked inside the library call.
- **[Released hosts that follow today's docs use `:latest`]** → Their next fresh pull or update after the first `main` build of this change gets an ABI 3 plugin and fails cleanly (Migration Plan). Accepted (user decision: no backward compatibility). The docs switch release users to `stable*`, and `CHANGELOG.md` says to pin `stable*` or a version tag.
- **[Exact ABI matching]** means any ABI bump needs fresh plugins → Accepted (user decision). A release host on `stable*` is handed the newer plugin once a later release bumps the ABI. It fails before download, the error names the version tag to pin, and the cached plugin keeps working until an update succeeds.
- **[A nightly host and `latest*` can disagree around an ABI bump]** → Plugins rebuild on every `main` push that touches `crates/querymt/**`; the nightly host builds on a schedule. A fresh pull or update in between fails cleanly and keeps the cached plugin. Updating the host ends it.
- **[The pin hint can name a tag that does not exist yet]** → On a host built from `main` before its version is released. The message also says to update the host (§7).
- **[Leaked libraries]** → A process that loads many distinct plugin files keeps them mapped. Every file is a different provider, so the count is bounded by the config.
- **[Miri may not run the multi-thread runtime in reasonable time]** → The shim uses a current-thread runtime under `cfg(miri)` (§9). The multi-thread paths are covered by the fixture tests and the 10 000-call drop test instead.

## Migration Plan

1. Land the change. The next `main` build publishes `latest*` and `0.6.0-dev.<sha7>*` tags with `mt.query.plugin.api=3`. The `stable*` tags and every existing version tag stay untouched, still pointing at ABI 2 builds.
2. Hosts built before this change (ABI 2):
   - On `stable*` or a version tag, they keep working until the next release.
   - On `latest*`, their next fresh pull or update gets an ABI 3 library and fails cleanly. `NativeLoader::validate_descriptor` looks for `querymt_plugin_api`, which no longer exists, and reports it missing. No undefined behavior. Such a host has no check before download, so the update also replaces its cached plugin. The way back is to pin `stable-<feature>` or a version tag and pull again.
3. The next release tag publishes ABI 3 plugins under `0.6.0*` and `stable*`. From then on an ABI 2 host on `stable*` fails the same clean way and pins a version tag from before the release, such as `0.5.2-<feature>`.
4. A new host that finds an ABI 2 artifact in its cache pulls again.
5. Mesh peers are upgraded together. A mixed mesh keeps working for everything except inline media and cloned-voice audio sent from a new peer to an old one, which fail to decode.
6. **Rollback:** revert the change and republish. The registry keeps every tag, so pinned version and digest references stay valid. The unversioned per-platform tags are not deleted; they just stop moving.

## Benchmark-driven decisions

Four optimizations are left out of the first implementation. Each has a measurement that decides it after the first full benchmark run (task 6.4). None changes the specs. The numbers and the outcome of each are recorded here.

| Optimization | Deciding measurement | Rule |
|---|---|---|
| Batch several chunks into one `emit` (as the mesh does with `ChunkBatch`) | `stream/native/chunks_100000`, `concurrent_stream/native/streams_16` | Skip if one native stream sustains at least 100 000 chunks/s. Otherwise add batching; it changes the wire snapshot, not the ABI version, as long as it lands before the first ABI 3 release. |
| Reuse the request buffer per provider proxy | `history/native/messages_1000` | Apply if an A/B run improves the case by 5 % or more. |
| Copy requests above a size threshold and decode them on the plugin runtime | `call_return/native/history_1000` | Apply, with a 64 KiB threshold, if the p50 exceeds 1 ms. |
| Keep MessagePack | `codec/*/encode_history_1000`, `codec/*/decode_history_1000` | Keep unless JSON is faster on both. A codec switch would be decided with the user before the first ABI 3 release. |

## Open Questions

- None that change the specs or the task breakdown. The thresholds above (100 000 chunks/s, 5 %, 1 ms, 64 KiB) are starting values; task 6.4 may revise them with the measured numbers and records the reason.
