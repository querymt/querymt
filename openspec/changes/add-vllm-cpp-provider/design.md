# Design

## Context

Sources read for this design, all read-only:

- QueryMT `dev` at `935804c72ed8c6d2b5d234bd941a4cf429cc5cfa`.
- The prototype: stash commits `00020b0f4660520c1221ee2eabf64951b96d3925` (provider, 11 files, 2,071 lines) and `252fe51477bd51a3b384d3b85c30971581dd4970` (host library lifetime) in the main checkout on the build host.
- The readiness audit of 2026-12-16 (section 13 of the ABI 30 implementation report) and the status page of 2026-12-14.
- `querymt/vllm-cpp-rs` at `d0fdd5330c9ead16c31f5a23b3bdf06b22d29db3` (branch `docs/abi30-close`, crate version 0.0.2, native ABI 30).
- The native sources at the pinned submodule commit `362df8624f63f07a78c48b93efdb6a4a723a9b54`.

Nothing was built or run for this design. Every statement about native behaviour comes from source and is confirmed, or corrected, by the gates below before the implementation relies on it.

### What the plugin host gives a native provider

- `crates/querymt/src/plugin/mod.rs` `NATIVE_PLUGIN_ABI` is 3. A plugin implements `LLMProviderFactory` and calls `querymt::export_native_plugin!` once, behind its `native` feature (`crates/providers/llama-cpp/src/lib.rs`, `crates/providers/mrs/src/factory.rs`).
- `crates/querymt/src/plugin/native_export.rs` `__private::factory_job` runs `from_config` on the blocking pool. Loading a model inside `from_config` is therefore allowed, and both existing native providers do it.
- `__private::begin_call` runs every job on the plugin's own tokio runtime, at most 4 workers by default (`worker_count`). On cancel it drops the job future on a runtime worker (`tokio::select!` in `begin_call`). A provider's future and stream must therefore drop without blocking.
- `__private::stream_job` stops polling the provider's stream while the host has paused it (`EmitControl::Pause`).
- `__private::release_provider` runs provider destructors on the blocking pool. `__private::release_factory` waits for those and for cancelled calls, then drops the factory on the blocking pool and waits for that destructor. It does not know about threads a provider started.
- The host never unloads a native plugin library (spec `native-plugin-abi`, "Native plugin libraries are never unloaded"). Plugin code can therefore keep running on its own threads after a call was cancelled.
- `crates/querymt/src/chat/mod.rs` `ChatCapabilities` has `context_window` and `tool_updates`. `crates/querymt/src/error.rs` `ProviderErrorKind::ContextWindowExceeded` exists, and `crates/agent-services/src/accounting/dispatch.rs` acts on it. `crates/providers/ollama/src/lib.rs` shows the pattern of classifying it from the vendor's message.

### What the bindings give

At `d0fdd53`, `vllm-cpp` offers, for text chat:

- `ModelParams::default().with_model_path(..)?.with_device(..).with_max_model_len(i32).with_max_num_seqs(i32).with_kv_cache_memory_bytes(i64).with_gpu_memory_utilization(f64).with_prefix_caching(Toggle).with_tool_parser(..)?.with_reasoning_parser(..)?` and `Engine::load_with_params(&ModelParams)`. The old `Engine::builder` is gone.
- `Engine` is `Clone`, `Send` and `Sync`; clones share one native engine. Dropping the last clone frees it; native teardown joins the engine's workers. Loads are serialized inside the crate (`ENGINE_LOAD`).
- `Engine::chat_json(&str) -> Result<String, Error>` and `Engine::chat_stream_json(&str, FnMut(StreamEvent) -> StreamControl) -> Result<StreamOutcome, Error>`. Both block the calling thread. `StreamEvent { delta: String, finished: bool }`; for chat, `delta` is one JSON chunk without the SSE framing. Returning `StreamControl::Stop` ends the generation; `StreamOutcome::stopped_by_callback` reports it. A panic in the callback is caught and resumed after the native call returned.
- `Device::{Auto, Cpu, Cuda}`. There is no explicit Vulkan, Metal or ROCm selector in the C API: a build with one of those backends uses it through `Auto`.
- `HuggingFaceModel::safetensors(repo)` / `::gguf(repo, file)` with `.revision(..)`, `.cache_dir(..)`, `.offline(bool)`, `.progress(bool)`, `.resolve() -> Result<PathBuf, HuggingFaceError>` (feature `hf`).
- `Error` with `InvalidArgument`, `ModelLoad`, `Runtime`, `NativeUnknown`, `UnknownStatus`, `AbiMismatch`, `InvalidConfiguration`, `HuggingFace(..)` and others, each carrying the native diagnostic.
- `abi_version()`, `expected_abi_version()`, `version()`.
- Also embeddings, transcription, speech, video, NER, diarization and `Request` (submit and cancel of a raw prompt). None is used here.

Documented limits that shape this design:

- `Request` cancellation takes a raw prompt, not chat JSON. A chat can only be stopped from its stream callback.
- ABI 30 refuses a prompt that fills or exceeds the effective `max_model_len`. `vllm-cpp/tests/lifecycle.rs` `native_context_boundaries_leave_the_engine_usable` asserts the message contains `maximum model length of 128` for `chat_json` and `chat_stream_json`, and that the engine stays usable.
- Native streaming refuses processed media before the first event; blocking chat accepts it.
- MLX returns corrupt text from the second request on. CUTLASS batches can differ from serial runs. The device results were measured through the bindings, never through a QueryMT provider.

Read from the native sources at `362df86`:

- `include/vllm.h`: `max_model_len <= 0` means the model's `max_position_embeddings`; `max_num_seqs <= 0` means 8; a null `tool_parser` is detected from the chat template and falls back to `hermes`.
- `src/vllm/entrypoints/openai/serving_chat.cpp`: a parsed tool call sets `finish_reason` to `tool_calls` in the blocking and the streaming path, whatever ended the generation. `max_tokens` above `VT_SERVER_MAX_NEW_TOKENS` (default 4096, 0 disables, read once per process) is lowered without an error. A rendered prompt above the byte bound derived from the context is refused with `This model's maximum context length is N tokens...`. `VT_SERVER_MAX_PROMPT_CHARS` is an optional operator limit, unset by default. Usage is sent when `stream_options.include_usage` is set. Separated reasoning is in the field `reasoning`.
- `src/vllm/v1/engine/input_processor.cpp`: the token-level refusal says `...the maximum model length of N`.

## Goals / Non-Goals

**Goals**

- A provider that an agent can use for a whole session: chat, streaming, tools, cancel, usage, a context window, and overflow reported so compaction can act.
- No blocking of the plugin runtime's workers, in any path.
- Structure and conventions of `qmt-llama-cpp` and `qmt-mrs`, so the next person knows where things are.
- Model-free tests for all provider logic; real-model checks small enough to run on a laptop CPU.
- A bindings pin that can move to the merged stack, to `0.0.3-pre` and to crates.io by editing one line.

**Non-Goals**

See the proposal. In short: no non-chat operations, no media input, no reasoning control, no publish lane, no MLX, no native patches.

## Decisions

### D1. Rewrite; do not port the prototype

The audit proposed a minimal port (copy 10 files, fix the drift). The owner asked for a rebuild. The prototype's core choices are also the ones that have to change: it joins native threads in `Drop`, fails requests when the engine is busy, fails a turn when a tool reply might be truncated, reads and enforces caps that the native engine no longer has, and reports no context window. What is worth keeping is listed in D21. The new crate is written against `dev` and the new bindings, with the prototype open for reference only.

### D2. Crate layout

`crates/providers/vllm-cpp`, package `qmt-vllm-cpp`, provider name `vllm_cpp`, `crate-type = ["cdylib", "rlib"]`, `[package.metadata.qmt] type = "native"`, and `[lints] workspace = true` (a new crate has no reason for the opt-out that `qmt-llama-cpp` and `qmt-mrs` carry).

| Module | Holds |
| --- | --- |
| `lib.rs` | `create_factory`, `VllmCppFactory` (`LLMProviderFactory`), `export_native_plugin!` behind `cfg(feature = "native")` |
| `config.rs` | `VllmCppConfig` (serde, schemars, `deny_unknown_fields`), `Device`, validation |
| `model.rs` | model resolution, `LoadPlan` (config to `ModelParams`), `EngineKey`, `SharedEngine`, the factory's single-slot cache |
| `request.rs` | conversation and tools to the native chat JSON; the effective output cap |
| `decode.rs` | `Decoder`: native stream chunks to `StreamChunk`s; the finish rule of D15 |
| `generation.rs` | the `ChatDriver` seam, the generation thread, the channel, slots, the generation tracker |
| `provider.rs` | `VllmCppProvider`: `ChatProvider`, `CompletionProvider`, `EmbeddingProvider`, `LLMProvider` |
| `error.rs` | `vllm_cpp::Error` to `LLMError` (D16) |
| `live_tests.rs` | `#[cfg(test)]`, ignored, env-gated real-model tests, as in `crates/providers/llama-cpp/src/live_tests.rs` |
| `tests/native_plugin.rs` | loads the built cdylib through `querymt::plugin::host::native::NativeLoader` |

Nothing in `crates/querymt` changes. The provider is not built for `wasm32-wasip1`, Python or mobile-ffi.

### D3. Bindings pin: git revision of the stack top, later crates.io

```toml
vllm-cpp = { git = "https://github.com/querymt/vllm-cpp-rs", rev = "d0fdd5330c9ead16c31f5a23b3bdf06b22d29db3", default-features = false, features = ["bundled", "hf"] }
```

Crate-local, like `llama-cpp-2` in `qmt-llama-cpp`, and not optional: the crate has no build without it. No workspace dependency is added or changed, so the wasm providers build for `wasm32-wasip1` exactly as before; `qmt-vllm-cpp` itself is never built for that target. Reasons:

- A `rev`, not a `branch`: `docs/abi30-close` is the head of an unmerged draft stack and can be rebased or deleted. A branch pin would move under the lockfile; a rev pin fails loudly instead.
- crates.io has only 0.0.1 (ABI 17 era). The tag `v0.0.2` is ABI 17 and can overflow on an overlong prompt, which rules it out for agent histories.
- `default-features = false` with `bundled` and `hf` is the bindings' default set written out, so a later default change does not silently alter the build. `serde` is not enabled: the provider serializes its own JSON and calls `chat_stream_json`.

The pin moves three times, each a one-line change plus `Cargo.lock`:

1. to the commit on `main` once the stack is merged (the draft rev can become unreachable when its branch is deleted; see Risks);
2. to the follow-up that re-pins native to a newer upstream `main` with the C API unchanged, version `0.0.3-pre`;
3. to `vllm-cpp = "0.0.3"` from crates.io when it is published.

To keep those moves free of code changes, the provider uses only: `ModelParams` and its `with_*` setters, `Engine::load_with_params`, `Engine::chat_stream_json`, `StreamEvent`, `StreamControl`, `StreamOutcome`, `Device`, `Toggle`, `HuggingFaceModel`, `Error`, `HuggingFaceError`, `abi_version`, `expected_abi_version` and `version`. It does not depend on `vllm-cpp-sys` directly and does not match native error codes. Everything it assumes about native text (D12, D15) is asserted by a live test, so a re-pin that changes it fails a named test instead of changing behaviour silently.

### D4. Cargo features, one per backend

```toml
[features]
default = ["native"]
api = ["querymt", "querymt/tracing"]
native = ["api", "querymt/native-plugin"]
cuda = ["api", "vllm-cpp/cuda"]
vulkan = ["api", "vllm-cpp/vulkan"]
metal = ["api", "vllm-cpp/metal"]
rocm = ["api", "vllm-cpp/rocm"]
```

This is the shape of `crates/providers/llama-cpp/Cargo.toml`. CPU is the build without a backend feature. Not forwarded: `mlx` (native corruption), `cuda-cutlass` and `triton-aot` (need extra SDK directories; CUTLASS batches differ from serial), `diarization`, `system`, `dynamic-link`.

`device` (config) has `auto` (default), `cpu` and `cuda`, mapping to the bindings' `Device`. `auto` is the default because it is the only way to reach Vulkan, Metal and ROCm, and because it is what the build feature means in `qmt-llama-cpp`: build with a backend, get that backend. `cuda` is refused at configuration time in a build without `cfg(feature = "cuda")`, before the model is resolved, so a wrong build does not download gigabytes first. The load log line names the backends compiled in and the requested device. It cannot name the device that was granted: the text engine has no such query, and `auto` can fall back to the CPU. The docs say so.

### D5. Model configuration and resolution

Keys and rules are in spec `vllm-cpp-model-loading`. Choices behind them:

- `model` is a local path when it exists, otherwise a Hugging Face repository. An existing path always wins, so a local directory is never shadowed by a repository of the same name.
- Resolution uses the bindings' `HuggingFaceModel`, not `querymt-provider-common` (`download_hf_file_sync`, `parse_model_ref`). vllm.cpp's main format is a safetensors snapshot directory, which the provider-common helpers (single GGUF files) cannot resolve. `hf-hub` 0.5 is already in `Cargo.lock`. `querymt-provider-common` is not a dependency of this crate.
- `hf_revision` takes a branch, tag or commit and defaults to `main`; `offline` defaults to `false`. The prototype demanded a 40-character commit and defaulted to offline. That is stricter than every other local provider and makes the first run fail by default. A user who wants a reproducible or air-gapped setup sets `hf_revision` to a commit and `offline = true`.
- Download progress is off (`.progress(false)`): there is no terminal in a plugin.
- Resolution and load run inside `from_config`, on the blocking pool (see Context).
- The path handed to the engine is the resolved one, not its canonical form: native tells GGUF from a directory by the file extension, and a hub snapshot's files are symlinks to extensionless blobs. The canonical path is used for the engine identity only.

### D6. One engine per factory, shared by identity

`VllmCppFactory` holds `Mutex<Option<CachedEngine>>`, the single-slot cache of `LlamaCppFactory::model_cache` and `MistralRSFactory::model_cache`. `EngineKey` is the canonical model path, `device`, and every load option. `system`, `max_tokens`, `temperature` and `top_p` are not in it.

`SharedEngine { engine: vllm_cpp::Engine, slots: Arc<tokio::sync::Semaphore>, max_model_len: Option<u32>, tracker: GenerationTracker }` is held in an `Arc` by the cache, by each provider on that engine, and by each running generation thread. Nothing else holds it. In particular a chat future and a reply stream do not, so the engine is never freed on a runtime worker: its last owner is a provider (destroyed on the blocking pool), the factory (same) or a generation thread.

The cache lock is held across resolve and load. A second open of the same model waits and then finds the engine; this happens on blocking-pool threads.

A different key replaces the cached engine. The old one lives until its providers and generations are gone, so two engines can be in memory for a while. On a 24 GB card that can exhaust VRAM. The provider logs a warning when it replaces an engine that still has other owners. Keeping several engines on purpose is out of scope.

### D7. One native path for both chat forms

Both `chat` and `chat_stream` call `Engine::chat_stream_json`. `chat` consumes the same event stream and folds it with `querymt::chat::ChatStreamAccumulator`.

Reasons: `chat_json` cannot be stopped once started, while a stream stops at the next callback; and one decoder, one finish rule and one error path serve both forms. The cost is that media input stays unavailable (native streaming refuses it), which is a non-goal anyway.

The request always carries `"stream": true` and `"stream_options": {"include_usage": true}`.

### D8. Threading: one OS thread per running generation

`chat_stream_json` blocks for the whole generation, so it runs on a dedicated thread (`std::thread::Builder`, named `qmt-vllm-cpp-gen`), as `LlamaCppProvider::chat_stream` and the prototype do. It is not `spawn_blocking`: the provider is also usable as an `rlib` without the plugin runtime, and generations would otherwise compete with model loads and destructors for the blocking pool.

The thread owns an `Arc<SharedEngine>`, its slot permit, a tracker guard and the sending half of the channel. It is never joined. Its panics are caught (`catch_unwind`) and sent as an error. Plugins are built with `panic = "unwind"`, which the host shim already requires.

```mermaid
sequenceDiagram
    participant H as Host shim (runtime worker)
    participant P as VllmCppProvider
    participant S as Slots (semaphore)
    participant T as Generation thread
    participant N as Native engine

    H->>P: chat_stream(call)
    P->>P: build request JSON (fail early on invalid input)
    P->>S: acquire_owned().await
    S-->>P: permit
    P->>T: spawn(engine, permit, tracker guard, tx)
    P-->>H: stream (rx only)
    T->>N: chat_stream_json(json, callback)
    loop each native chunk
        N->>T: callback(StreamEvent)
        T->>T: stop requested or tx closed? return Stop
        T->>H: decoded StreamChunks (unbounded send)
    end
    N-->>T: Ok(outcome) or Err
    T->>H: Usage, completed calls, Done, or an error
    T->>S: drop permit
    Note over H,T: Cancel: the host drops the stream on a worker. rx closes at once. The thread sees it at the next callback, returns Stop, and frees its slot when native returns.
```

### D9. Concurrency: wait for a slot, do not fail

`SharedEngine::slots` has `max_num_seqs` permits. A request acquires an owned permit with `acquire_owned().await` before its thread is spawned. `tokio::sync::Semaphore` is fair (arrival order) and needs no runtime of its own. The engine is loaded with the same `max_num_seqs`, so the native scheduler never queues on top.

- Waiting instead of failing: an agent with delegates sends parallel requests as a matter of course. The prototype answered "capacity reached" at once, which turns normal use into provider errors. `qmt-llama-cpp` also makes requests take turns (`hold_generation`).
- Waiting costs no thread: the wait is an `await` on a runtime worker, which is free for other jobs meanwhile.
- A cancelled waiter is a dropped future: it never gets a thread and never touches the engine.
- There is no queue limit of the provider's own. Waiters are host calls; the host bounds them.
- `chat_stream` returns its stream after the permit is acquired. The time spent waiting is thus part of the call, where the host's cancel still works.
- Default `max_num_seqs = 1`, range 1 to 64. Native's own default is 8. One is the predictable choice for a local model: memory use does not depend on load, and output does not depend on what else is batched (Metal and CUTLASS runs showed batch-dependent continuations). The upper bound keeps a typo from asking the scheduler for thousands of sequences.

### D10. Cancellation: stop at the next event, never join

The receiver is the only thing a chat future or stream owns. Dropping it closes the channel. The callback checks `tx.is_closed()` and the tracker's stop flag (D17) first, and returns `StreamControl::Stop`. There is no `Drop` that waits. This replaces the prototype's `Drain` and `WorkerStream`, which joined the thread and would hold one of at most four runtime workers until native returned.

Limits, stated in the docs:

- Native delivers no event while it processes the prompt. A cancel during a long prefill takes effect at the first token.
- A cancelled generation keeps its slot until native returns, so the slot count stays true.

### D11. Backpressure: buffer, do not block the native callback

The channel is unbounded (`futures::channel::mpsc::unbounded`, as in `LlamaCppProvider::chat_stream`). The prototype used a 16-slot channel and `blocking_send` inside the native callback. When the host pauses a stream, that blocks a native delivery thread for as long as the pause lasts, and whether this stalls other sequences of the same engine is not documented.

An unbounded channel is safe here because one reply is bounded: at most the effective output cap in tokens (D13), a few megabytes of events at worst. A consumer that never reads costs that much memory and nothing else.

### D12. Context window and overflow

- `capabilities()` returns `ChatCapabilities::NONE.with_streaming(true).with_options(GenerationOptionSupport { max_tokens: true, reasoning_effort: false })`, plus `with_context_window(max_model_len)` when the key is set. This follows `crates/providers/llama-cpp/src/provider.rs` `chat_capabilities`, which reports the window only when it knows it.
- `max_model_len` is optional. The C API cannot report the effective limit, and reading `max_position_embeddings` from the checkpoint would repeat native logic for two formats. Without the key the provider reports no window and warns once, naming the key, as `qmt-llama-cpp` does for `n_ctx`.
- The provider does not count or truncate prompts. Native refuses an overlong prompt, and the provider classifies the refusal: an error whose message contains `maximum model length` or `maximum context length` becomes `LLMError::ProviderResponseError(ProviderFailure::new(ProviderErrorKind::ContextWindowExceeded, message))`. Matching text is the pattern of `crates/providers/ollama/src/lib.rs`; the bindings expose no finer code. The two substrings are constants in `error.rs`, and the live test `real_overlong_prompt_is_a_context_window_error` fails if a re-pin changes the wording.
- The prototype's 200,000-byte request cap is dropped. Native removed that default and derives its byte bound from the context.

### D13. Output cap

`max_tokens` defaults to 4096 and a per-request value replaces it. Native lowers anything above `VT_SERVER_MAX_NEW_TOKENS` (default 4096) without saying so. The provider reads that variable once (it never writes the environment), lowers the cap itself, logs the lowering at debug level, and uses the lowered value as the effective output cap. The finish rule of D15 needs the true cap: with the requested value it would miss every cut at the native cap.

The prototype rejected a request above the cap. Since the agent's output-limit recovery raises `max_tokens` on its own (spec `output-limit-recovery`), rejecting would fail turns that native would simply have capped.

### D14. Usage

Requested on every call. `prompt_tokens` becomes `Usage::input_tokens`, `completion_tokens` becomes `output_tokens`; the other counts stay 0. Exactly one `StreamChunk::Usage` precedes `Done`. Missing usage is not an error: the reply completes without a usage event and a warning is logged. The prototype failed such a reply; a missing count is not a reason to lose an answer.

### D15. Tool calls and the finish-reason quirk

Tools are sent as given, with `tool_choice: "auto"`. Without tools the request has neither field. The decoder accumulates each call by index, emits `ToolUseStart` once id and name are known, `ToolUseInputDelta` per fragment, and decides at the end.

Native sets `finish_reason` to `tool_calls` whenever it parsed a call, also when generation stopped at the output cap or the context limit. The true reason is lost, and the last call's arguments may be cut. The prototype answered with an error unless usage proved that no limit was reached, and so failed the turn, also for replies that were whole. This design recovers the reason instead:

```mermaid
flowchart TD
    A[native finish_reason] -->|stop / length| P[pass through]
    A -->|abort / error| E1[provider failure, unknown_permanent]
    A -->|tool_calls| B{cut at a limit?}
    B -->|output tokens >= effective cap| L
    B -->|input + output >= max_model_len| L
    B -->|usage missing and some arguments incomplete| L
    B -->|no| C{all arguments complete JSON objects?}
    C -->|yes| T[complete every call, Done tool_calls]
    C -->|no| E2[response-format error]
    L[complete the calls with complete arguments, drop the others, Done length]
```

- A JSON object is self-delimiting. If a call's arguments parse as a complete object, the model closed it, and a cut can only have removed what came after. Such a call is intact and is completed.
- A cut reply ends with `FinishReason::Length`. That is what spec `output-limit-recovery` ("Replies cut off mid-tool-call are length outcomes") expects from a provider, and the agent's recovery (retry at the ceiling, middleware, stop hooks) takes over.
- The comparison is `>=`. A reply that ends exactly at a limit with all calls complete is reported as `length` although it may have been whole. The cost is one unnecessary recovery step, not a failed turn.
- Without `max_model_len` only the output-cap test and the completeness test apply.
- A call to a tool that was not offered is an error. No argument repair is attempted.

The definitive fix is upstream: keep `length` when a limit ended the generation. See Open Questions.

### D16. Error classification

| Source | Result |
| --- | --- |
| Configuration: unknown key, missing `model`, value out of range, `cuda` without the feature | `LLMError::InvalidRequest`, naming the key |
| Request: attachment, tool-change message | `LLMError::InvalidRequest` (`querymt::chat::reject_tool_changes` for the second) |
| `Error::HuggingFace(CacheMiss)` with `offline = true` | `LLMError::InvalidRequest`, naming `offline` |
| Other `Error::HuggingFace`, `Error::ModelLoad`, `Error::AbiMismatch`, `Error::InvalidConfiguration`, `PathEncoding`, `InteriorNul` at load | `LLMError::ProviderError("vllm_cpp: ...")` with the native diagnostic |
| Any native error whose message contains `maximum model length` or `maximum context length` | `ProviderResponseError`, kind `ContextWindowExceeded` |
| Other `Error::InvalidArgument` during a request | `ProviderResponseError`, kind `InvalidRequest` |
| `Error::Runtime`, `NativeUnknown`, `UnknownStatus`; native finish `abort` or `error` | `ProviderResponseError`, kind `UnknownPermanent` |
| A chunk that is not the expected JSON; malformed arguments in an uncut reply | `LLMError::ResponseFormatError` with the raw chunk |
| Panic on the generation thread | `LLMError::ProviderError("vllm_cpp: generation panicked: ...")` |
| Stopped by the callback | nothing is sent: nobody is listening |

`UnknownPermanent` rather than `UnknownTransient` for runtime failures: a local engine that failed will fail the same way on an immediate retry, and a retry loop on a model that does not fit the GPU helps nobody.

The prototype turned every failure into `ProviderError(String)`.

### D17. Shutdown and lifetime

The host leaks the library, so code on a generation thread stays valid. What is not covered is process exit while a thread is still inside native code: static destructors and GPU teardown would run under it. `release_factory` waits for provider destructors and cancelled calls, not for threads it does not know.

`GenerationTracker` (an `Arc` with a stop flag, a count and a `Condvar`) is created with the factory and shared with every `SharedEngine` it loads. Each generation thread holds a guard that counts it. `Drop for VllmCppFactory` sets the stop flag (every callback then returns `Stop`), waits until the count is zero for at most 10 seconds, and logs a warning if generations remain. The factory destructor runs on the blocking pool, so the wait blocks no runtime worker. In the normal case all engines are freed before the process ends.

The limit is a constant with a test-only override, so the timeout scenario does not take 10 seconds to test.

The prototype's host patch (stash `252fe51`: wrappers that keep the `Library` alive for providers and streams) is obsolete and is not ported.

### D18. Logging

The `log` crate; the host shim forwards records (spec `native-plugin-abi`, "Plugin log records reach the host logger"). Targets are the module paths under `qmt_vllm_cpp`.

- info: engine load (model path, requested device, compiled backends, native version and ABI, `max_model_len`, `max_num_seqs`, load time); engine reuse; engine freed.
- warn: no `max_model_len`; an engine replaced while still in use; a reply without usage; generations left at shutdown.
- debug: a request waiting for a slot; start and end of a generation with token counts and duration; a lowered output cap; a stop observed.
- Never: message content, tool arguments, a Hugging Face token.

Native code writes its own diagnostics to stderr. Routing them through the host logger is not part of this change.

### D19. Packaging and CI

- **Workspace**: `crates/providers/*` is a member glob in the root `Cargo.toml`, so the crate joins the workspace without an edit there. Providers are not in `default-members`, so a plain `cargo build` does not compile native code.
- **hakari**: add `qmt-vllm-cpp` to `[traversal-excludes] workspace-members` in `.config/hakari.toml`, next to the other providers. Then `cargo hakari generate` must leave `crates/workspace-hack` unchanged and `cargo hakari verify` must pass. Without the exclude, hakari would unify the agent stack's host features into a provider build.
- **Cargo.lock**: gains `qmt-vllm-cpp`, `vllm-cpp`, `vllm-cpp-sys`. `hf-hub` 0.5.0 and `cmake` are already locked.
- **CI lane**: a `test-vllm-cpp` job in `.github/workflows/test-providers-native.yml`, a copy of `test-llama-cpp`: `ubuntu-latest`, `cmake` and `build-essential`, cache key `native-vllm-cpp`, `cargo llvm-cov nextest --package qmt-vllm-cpp --lib --tests --features native`, plus a `vllm-cpp` path filter and the `push` path. Like the others it runs on pull requests only with the `test-native` label. It is CPU-only and model-free: no test in the default set downloads or loads a checkpoint.
- **Not in the general lanes**: `test-providers.yml` (wasm providers) and `lint.yml` are checked by the implementer and left alone unless they enumerate native providers.
- **No publish lane** in this change (non-goal). `publish-llama-cpp.yml` and `scripts/ci-native-changed.sh` are the models for it later.
- **Docs**: a `vllm_cpp` section in `docs/docs/core/available-providers.md` (keys, devices and build features, the limits of D10, D12, D13 and D15, a TOML example that a test parses), a commented native entry in `providers.example.toml`, and `CHANGELOG.md` under "Unreleased". The crate has no README of its own, like the other providers.
- **Build environment on the build host**: the default devShell for CPU; `nix develop .#cuda` (`flake.nix` `devShells.cuda`, CUDA 12 toolkit) with `VLLM_CPP_CUDA_ARCHITECTURES=86` and a separate `CARGO_TARGET_DIR` for the RTX 3090.

### D20. Tests and the seam that makes them model-free

`generation.rs` takes the native call through a small trait:

```rust
pub(crate) trait ChatDriver: Send + Sync + 'static {
    fn chat_stream(
        &self,
        request_json: &str,
        on_event: &mut dyn FnMut(StreamEvent) -> StreamControl,
    ) -> Result<StreamOutcome, vllm_cpp::Error>;
}
```

`vllm_cpp::Engine` implements it by calling `chat_stream_json`. Tests implement it with scripted events, blocking steps and failures. Everything above the driver (slots, thread, channel, decoder, finish rule, cancellation, shutdown, error mapping) runs through the production code path without a model. The prototype had the same idea as a closure parameter; a trait lets `SharedEngine` hold the driver, so the provider type is tested too.

Three layers:

1. **Model-free unit tests** (default set, run in CI): every scenario of both specs that is not marked live. They link the native library but load nothing.
2. **Plugin load test** (`tests/native_plugin.rs`, ignored, needs `QMT_VLLM_CPP_PLUGIN` pointing at the built cdylib): loads it with the host's `NativeLoader`, checks the description, the schema and model listing. No checkpoint.
3. **Live tests** (`src/live_tests.rs`, ignored, need `QMT_RUN_LIVE_VLLM_CPP=1`): `Qwen/Qwen3-0.6B` safetensors at revision `c1899de289a04d12100db370d81485cdf75e47ca`, the checkpoint the bindings' own tests use and verified on CPU, CUDA, Vulkan, Metal and ROCm. About 1.5 GB, public, no token. `QMT_VLLM_CPP_MODEL` overrides it with a local path; `QMT_VLLM_CPP_DEVICE` selects `cpu` (default) or `cuda`. Without the variable each test prints "skipped" and passes, like the `QMT_RUN_LIVE_*` tests elsewhere.

The live tests are the acceptance tests of the specs' "real model" requirements. The tiny random checkpoint of the bindings (`vllm-cpp/tests/support/tiny_model.rs`) is not used: it cannot answer a question or call a tool.

### D21. What is kept from the prototype, and what is dropped

| Prototype | Decision |
| --- | --- |
| Module split config / factory / messages / response / streaming / worker | Kept in spirit, renamed to the layout of D2 |
| `Decoder` state machine: tool accumulation by index, identity checks, single `Done`, usage before `Done`, nothing after finish | Kept as the reference for `decode.rs`; its tests are rewritten against the new finish rule |
| Engine cache keyed by canonical path and load options, not sampling options | Kept (D6) |
| Load from the named path, identity from the canonical path | Kept (D5) |
| `cuda` refused before model resolution in a non-CUDA build | Kept (D4) |
| Closure seam for model-free worker tests | Kept as a trait (D20) |
| Unknown config keys rejected; JSON schema exported | Kept |
| Hand-written v2 exports (`querymt_plugin_api`, `plugin_factory`, `plugin_init_logging`) | Dropped: `export_native_plugin!` |
| `Engine::builder` and bindings `1179fb3` | Dropped: `ModelParams` and `load_with_params` at `d0fdd53` |
| `Drain` / `WorkerStream` joining the native thread in `Drop` | Dropped: blocks a runtime worker (D10) |
| 16-slot channel with `blocking_send` in the native callback | Dropped (D11) |
| Fail at once when `max_num_seqs` requests run | Dropped: wait (D9) |
| Error unless usage proves a tool reply was not truncated | Dropped: finish `length`, keep complete calls (D15) |
| Blocking chat through `chat_json` | Dropped: cannot be cancelled (D7) |
| 200,000-byte request cap, 64-tool cap, 4 MiB output cap, rejecting `max_tokens` above the cap | Dropped: native bounds the prompt; the provider lowers the cap (D12, D13) |
| Explicit error for `reasoning_effort` | Dropped: the capability contract says unsupported options are ignored |
| Errors for signed reasoning, opaque items and unfinished tool history | Dropped: such items are not sent, so a session that began on another provider still works |
| `offline = true` by default and a mandatory 40-character `hf_revision` | Dropped (D5) |
| `device = "cpu"` by default | Dropped: `auto` (D4) |
| `response_format` config key | Dropped for now (non-goal) |
| Every failure as `ProviderError(String)`; no context window | Dropped (D12, D16) |
| Host stash `252fe51` (library lifetime wrappers) | Dropped: `dev` never unloads |
| Crate README with build recipes and October findings | Dropped: the docs page |
| Benchmark numbers (67 tok/s on Gemma 4) | Not carried over: measured on a patched native library |

## Gates for the implementer

Check these in order, before writing provider logic. Each has a stop condition; on a stop, report and wait.

| Gate | Check | Stop when |
| --- | --- | --- |
| G0 Environment | On the build host: `the build volume` has at least 40 GB free; the devShell enters; `cargo nextest --version` works (or the fallback is recorded); `git ls-remote https://github.com/querymt/vllm-cpp-rs` still lists `d0fdd53` or a successor named by the owner | Less than 40 GB free (it fell from 82 GB to 24 GB within half an hour on 2026-12-20, from unrelated builds, and recovered); the rev is gone and no successor is named |
| G1 It builds | A skeleton crate (factory that fails every open, `export_native_plugin!`) passes `cargo check -p qmt-vllm-cpp --no-default-features --features native` and `cargo build` of the same; record the build time and the size of the target directory | The bundled native build fails on the stock pin; it needs a patch to native or to the bindings; the submodule cannot be fetched |
| G2 The plugin loads | The built `libqmt_vllm_cpp.so` is listed in a scratch `QMT_HOME/providers.toml` and loaded by an isolated `qmtcode` built from the same checkout (fresh `HOME`, config, database and ports, as in `skills/querymt-dev/runtime.md`): the provider is described and its schema is shown. Never use the running development agent | The host refuses the ABI; loading crashes or hangs; a second provider plugin in the same process conflicts with it (symbol clash with the `llama_cpp` plugin's native code) |
| G3 A small model answers | Through the provider, on CPU, `Qwen/Qwen3-0.6B`: one blocking and one streaming reply. Record: the `Error` variant and text of a context refusal through `chat_stream_json`; the shape of the usage chunk; the tool-call delta shape and the parser native detects for Qwen3; the name of the reasoning field; the seconds between `Stop` and the native return; whether the process exits cleanly | Output is garbled or repeats (the stale-token fault of the October patch); a refusal crashes instead of returning an error; teardown crashes; any of this needs a native patch. No native patch is allowed (decision 0105) |
| G4 CUDA, optional | Only after G3. `nvidia-smi` shows enough free memory on the RTX 3090 (other models are served from this host; do not evict them). Build with `nix develop .#cuda`, `VLLM_CPP_CUDA_ARCHITECTURES=86`, a separate `CARGO_TARGET_DIR`; run the G3 checks with `device = "cuda"` | The card is in use and has less than 6 GB free; the build passes one hour; `the build volume` falls under 40 GB; output differs from CPU in a way that is not a later-token variation |

If G3 shows that a native fact in this design is wrong (the refusal text, the usage chunk, the finish values), the implementer proposes a spec update before changing a scenario.

## Risks / Trade-offs

- **The pinned rev is on an unmerged draft branch.** → If the branch is deleted or squashed the rev can become unfetchable, and builds from a clean cache fail. Mitigation: G0 checks it; the pin moves to the merged commit as soon as there is one; the provider is not merged to `dev` before the rev is reachable from the bindings' `main` (Open Question 1).
- **Native facts come from source, not from a run.** → G3 records each one before the implementation relies on it, and the live tests keep asserting them across re-pins.
- **A cancel during prefill waits for the first token.** → Documented. A slot is held meanwhile; with `max_num_seqs = 1` the next request waits that long. Only a native chat cancel handle removes this.
- **A reply exactly at a limit is reported as `length`.** → One extra recovery step. Accepted until upstream keeps the true reason.
- **Two engines can be loaded while one is being replaced.** → Warning in the log; documented. A user who switches models on a small GPU closes the old sessions first.
- **`auto` can fall back to the CPU without notice.** → The load line names the compiled backends; the docs say that `auto` proves nothing about dispatch; `cuda` is the strict choice.
- **Two native plugins in one process.** `llama_cpp` and `vllm_cpp` both link large C++ runtimes. → G2 loads both and stops on a conflict.
- **Build time and size.** The bundled native build compiles vllm.cpp from source, and CUDA more so. → Measured in G1 and G4; the CI job caches like the other native jobs and stays behind the label.
- **Vulkan, Metal and ROCm are forwarded but not run through the provider here.** → Stated in the proposal and the docs; the bindings' own evidence is cited, not repeated as a provider claim.
- **A generation thread that never returns** (a native hang) keeps its slot and its engine forever. → Shutdown is bounded at 10 seconds (D17). There is no watchdog in this change.

## Migration Plan

New provider, no existing behaviour changes, nothing to migrate. Rollback is removing the provider entry from `providers.toml`; the crate is not a default member and no other package depends on it.

The two prototype stashes stay untouched until the owner decides (Open Question 9).

## Open Questions

Collected for the owner, each with a recommendation. None blocks starting the implementation except where a gate says so.

1. **Pin on an unmerged draft.** Implement against `d0fdd53` now, or wait for the stack to merge? *Recommendation*: implement now on the rev; do not merge the provider to `dev` until the rev (or its merged equivalent) is on the bindings' `main`, then move the pin in the same pull request.
2. **Publish lane.** Add `publish-vllm-cpp.yml` (OCI, per backend) now or later? *Recommendation*: later, as its own change, after G3 and G4 are green and the bindings are on `main` or crates.io. A nightly lane on a draft rev would publish something nobody can rebuild.
3. **Default device.** `auto` or `cpu`? *Recommendation*: `auto`, as designed (D4).
4. **`max_model_len` optional or required.** *Recommendation*: optional with a warning, as designed (D12). Requiring it would be safer for agents but makes the smallest configuration two keys instead of one, unlike every other local provider.
5. **Concurrency default.** `max_num_seqs = 1` with waiting, or native's 8? *Recommendation*: 1 with waiting (D9).
6. **Smoke model.** `Qwen/Qwen3-0.6B` safetensors at `c1899de`, a 1.5 GB public download on first use. *Recommendation*: yes; it is the one checkpoint the bindings verified on every backend.
7. **Report the `length` to `tool_calls` rewrite upstream** (localai-org/vllm.cpp)? No report has been filed and none was authorized. *Recommendation*: file it; D15 is a workaround, and the fix is small upstream.
8. **Reasoning control.** Map `reasoning_effort` to `chat_template_kwargs` (for example `enable_thinking`)? *Recommendation*: a follow-up change; it is model-specific and needs its own scenarios.
9. **The prototype stashes** (`00020b0f4`, `252fe5147`) and the three idle October sessions. *Recommendation*: keep the stashes until the new provider passes G3, then drop both; the sessions can be archived now.
10. **More backend features** (`cuda-cutlass`, `triton-aot`, `mlx`). *Recommendation*: not in this change; `mlx` not until native is fixed.
11. **Where the branch lives.** The worktree was added to the HTTPS clone under `querymt-wt/muse-commentary`, because SSH to GitHub and the `gh` token both fail on the build host and the main checkout was not to be touched. The branch `feat/vllm-cpp-provider` exists only in that clone's git directory. *Recommendation*: fix the GitHub credentials on the build host before the implementation step, and push the branch then; do not remove `muse-commentary` before that.
