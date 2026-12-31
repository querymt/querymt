# Design

## Chosen by us

- Use opt-in bundled bindings initialization instead of process environment writes: the host is multithreaded.
- Disable the implicit native cap and default to one-second keepalives: let agent escalation and prefill cancellation work.
- Use one shared `n_threads`: the first request before pool use wins; later disagreements warn instead of breaking a session.
- Fit omitted context once before load: try the trained length capped at 32,768, then smaller 16K and 8K steps. Tools quickly fill 16K but an 8 GB device can run out of memory.
- Leave 1 GiB free like llama.cpp and refuse uncertain automatic fits: a memory failure may kill the host before an error can be returned.
- Drop an idle cache entry before sizing a replacement to avoid paying for both engines. Keep every live owner working.
- Reject `n_ctx` by name: host pruning would otherwise silently turn a copied llama.cpp limit into an automatic size.
- Accept `num_blocks` in recipes: a model with multiple KV groups can need more blocks even after shrinking the context.
- Use native template detection and GGUF metadata through our bindings, not a second marker table. Only a literal Hermes match gets the auto-call workaround.
- Add only six sampling keys and `enable_thinking` alongside the thread setting: no measured need for scheduler, dtype or llama.cpp-only tuning.
- Extend format 1 per factory, using the existing cache and explicit recipe selection: no second downloader per client, implicit repository matching or authoring work.
- Keep vLLM recipes local: peer offers and remote resolution are not needed to run one locally.
- Warn about predicted CPU selection and name the architecture: a compiled accelerator does not prove execution.
- **the owner in the morning:** authorize a bindings release or keep the draft on an exact Git revision. Report an unsuitable measured context ceiling or missing device evidence; do not silently change scope or publish.

This extension starts at QueryMT `071d98323` and published bindings `0.0.3-pre.2`. Original gates, review disposition, upstream observations and completed tasks are historical evidence, not proof of the new defaults or the four new hardware runs.

## Context

Sources read for this design, all read-only:

- QueryMT `dev` at `935804c72ed8c6d2b5d234bd941a4cf429cc5cfa`.
- The prototype: stash commits `00020b0f4660520c1221ee2eabf64951b96d3925` (provider, 11 files, 2,071 lines) and `252fe51477bd51a3b384d3b85c30971581dd4970` (host library lifetime): the October prototype, an unmerged stash that is not in the repository.
- The readiness audit of 2026-12-16 (section 13 of the ABI 30 implementation report) and the status page of 2026-12-14.
- `querymt/vllm-cpp-rs` at `f9e264b925e467a00662ac2b27d3001e70d933b1` (draft pull request #48, branch `chore/repin-upstream-0.0.3-pre`, crate version `0.0.3-pre`, native ABI 30).
- The native sources `localai-org/vllm.cpp` at `c68008bfb7f804e08ac9e0c4612f67c3e1274330`, the submodule commit of that revision.

The first version of this design (commit `bfc8513f`) was written against bindings `d0fdd53` and native `362df86`. An independent review on 2026-12-20 read the newer pair above and listed errors and gaps. This revision checked each finding against the same sources and records the outcome in "Review disposition" at the end.

Nothing was built or run for this design. Every statement about native behaviour comes from source and is confirmed, or corrected, by the gates below before the implementation relies on it.

### What the plugin host gives a native provider

- `crates/querymt/src/plugin/mod.rs` `NATIVE_PLUGIN_ABI` is 3. A plugin implements `LLMProviderFactory` and calls `querymt::export_native_plugin!` once, behind its `native` feature (`crates/providers/llama-cpp/src/lib.rs`, `crates/providers/mrs/src/factory.rs`).
- `crates/querymt/src/builder.rs` builds the configuration a provider receives: the binding's config, then the builder's own fields merged over it, then `prune_config_by_schema` (`crates/querymt/src/provider_config.rs`), which removes every top-level key the provider's schema does not name. Two consequences:
  - `system` arrives as an array. Each entry is a string, or an object `{text, cache}` when it carries a cache hint (`crates/querymt/src/params.rs` `impl Serialize for SystemPrompt`). `crates/providers/llama-cpp/src/config.rs` reads it into `Vec<String>` with `querymt::params::deserialize_system_vec`.
  - A key the schema does not name never reaches the provider. A typo in `[providers.config]` is dropped by the host, not rejected by the plugin.
- The agent builds a provider once per turn (`crates/agent-kernel/src/session/provider.rs`, module comment on provider caching). `from_config` therefore runs once per turn and must be cheap when the engine is already loaded.
- `crates/querymt/src/plugin/native_export.rs` `__private::factory_job` runs `from_config` on the blocking pool. Loading a model inside `from_config` is therefore allowed, and both existing native providers do it. The blocking closure holds its own `Arc` of the factory.
- `__private::begin_call` runs every job on the plugin's own tokio runtime, at most 4 workers by default (`worker_count`). On cancel it drops the job future on a runtime worker. A provider's future and stream must therefore drop without blocking.
- `__private::stream_job` stops polling the provider's stream while the host has paused it (`EmitControl::Pause`).
- `__private::release_provider` runs provider destructors on the blocking pool. `__private::release_factory` waits for those and for cancelled calls, takes the factory out of the shared slot and drops that reference on the blocking pool. Three limits:
  - It does not know about threads a provider started.
  - It waits for the cancelled job future, not for the blocking closure of a cancelled open. A download or load can still be running when it returns.
  - A `Describe` or `ListModels` job holds the factory in a future on a runtime worker. If one is in flight at release, the last reference is dropped there, and the factory destructor runs on a worker.
- Providers stay usable after their factory was released (`crates/querymt/src/plugin/host/native.rs`, doc comment of `NativeFactoryProxy`), and the shim creates a new factory on the next factory call (`Shared::factory`).
- A stream that ends without a terminal chunk is reported by the host as "native plugin stream ended without a terminal chunk" (`host/native.rs`).
- The host never unloads a native plugin library (spec `native-plugin-abi`, "Native plugin libraries are never unloaded"). Plugin code can therefore keep running on its own threads after a call was cancelled.
- `crates/querymt/src/chat/mod.rs` `ChatCapabilities` has `context_window` and `tool_updates`; `FinishReason` has `Stop`, `Length`, `ContentFilter`, `ToolCalls`, `Error`, `Other` and `Unknown`. `crates/querymt/src/error.rs` `ProviderErrorKind::ContextWindowExceeded` exists, and `crates/agent-services/src/accounting/dispatch.rs` acts on it. `crates/providers/ollama/src/lib.rs` shows the pattern of classifying it from the vendor's message.
- Spec `output-limit-recovery`: a `length` reply runs none of its tool calls, complete or not. A complete call gets a "skipped" result and an interrupted one gets `INVALID_JSON`. A `length` reply below the ceiling is discarded and retried once at the ceiling.

### What the bindings give

At `f9e264b`, `vllm-cpp` offers, for text chat:

- `ModelParams::default()` with `with_model_path(..)?`, `with_device(..)`, `with_max_model_len(i32)`, `with_max_num_seqs(i32)`, `with_num_blocks(i32)`, `with_kv_cache_memory_bytes(i64)`, `with_gpu_memory_utilization(f64)`, `with_prefix_caching(Toggle)`, `with_tool_parser(..)?`, `with_reasoning_parser(..)?`, a getter for each (among them `block_size()`), and `Engine::load_with_params(&ModelParams)`. The old `Engine::builder` is gone.
- `Engine` is `Clone`, `Send` and `Sync`; clones share one native engine. Dropping the last clone frees it; native teardown joins the engine's workers. Loads are serialized inside the crate (`ENGINE_LOAD`).
- `Engine::chat_json(&str) -> Result<String, Error>` and `Engine::chat_stream_json(&str, FnMut(StreamEvent) -> StreamControl) -> Result<StreamOutcome, Error>`. Both block the calling thread. `StreamEvent { delta: String, finished: bool }`. Returning `StreamControl::Stop` ends the stream; `StreamOutcome::stopped_by_callback` reports it. A panic in the callback is caught and resumed after the native call returned.
- `Device::{Auto, Cpu, Cuda}`. There is no explicit Vulkan, Metal or ROCm selector in the C API: a build with one of those backends uses it through `Auto`.
- `HuggingFaceModel::safetensors(repo)` / `::gguf(repo, file)` with `.revision(..)`, `.cache_dir(..)`, `.offline(bool)`, `.progress(bool)`, `.resolve() -> Result<PathBuf, HuggingFaceError>` (feature `hf`). An online `resolve()` always asks the Hub for the revision, also when every file is cached (`vllm-cpp/src/hf.rs`, "Resolve mutable revisions once, even when the file is already cached"). Only `offline(true)` avoids the network.
- `Error` is `#[non_exhaustive]`. Its variants include `AbiMismatch`, `InvalidArgument`, `ModelLoad`, `Runtime`, `NativeUnknown`, `UnknownStatus`, `InteriorNul`, `PathEncoding`, `InvalidUtf8`, `InvalidNativeOutput`, `CallbackPanicked`, `RequestCallbackThread`, `InvalidConfiguration` and `HuggingFace(..)`.
- `abi_version()`, `expected_abi_version()`, `version()`.
- Also embeddings, transcription, speech, video, NER, diarization and `Request` (submit and cancel of a raw prompt). None is used here.

Documented limits that shape this design:

- `Request` cancellation takes a raw prompt, not chat JSON. A chat can only be stopped from its stream callback.
- ABI 30 refuses a prompt that fills or exceeds the effective `max_model_len`. `vllm-cpp/tests/lifecycle.rs` `native_context_boundaries_leave_the_engine_usable` asserts the message contains `maximum model length of 128` for `chat_json` and `chat_stream_json`, and that the engine stays usable.
- Native streaming refuses processed media before the first event; blocking chat accepts it.
- MLX returns corrupt text from the second request on. The opt-in CUTLASS build can produce different text from plain CUDA and from serial runs. The original device results were measured through the bindings.
- `vllm-cpp-sys/build.rs` asserts on feature combinations (`system` with a backend, `rocm` on macOS) and panics for `cuda` without `VLLM_CPP_CUDA_ARCHITECTURES`. `--all-features` cannot build.

### What native does, read from the sources at `c68008b`

Context and KV pool (`src/vllm/entrypoints/model_loader.cpp` `ResolveNumBlocks`, `ResolveMaxModelLen`; `src/vllm/v1/core/kv_cache_utils.cpp`; `src/capi/vllm_c.cpp` `vllm_model_params_default`):

- The KV pool has `num_blocks` blocks of `block_size` tokens (default 32). `num_blocks` is taken, in this order, from an explicit `num_blocks`, from `kv_cache_memory_bytes` divided by the model's bytes per block, or from the fallback 256.
- `gpu_memory_utilization` sizes nothing. The profile run is not implemented; an explicit value prints a warning on stderr and the fallback applies.
- One block is held back as the null block. A full-attention model needs `ceil(max_model_len / block_size)` blocks for one request of full length. The default pool therefore holds (256 - 1) x 32 = 8,160 tokens.
- A set `max_model_len` that the pool cannot hold for one request fails the load (`check_enough_kv_cache_memory`). An unset one is fitted down to the pool, and the reduction is printed only on stderr (`INFO auto-fit max_model_len: reduced from ...`). The C API has no query for the fitted value.
- A model with several KV cache groups needs the sum over its groups per request.
- `vllm_model_params_default()` sets `max_num_seqs = 32`; a value of 0 or less becomes 8 in `ResolveMaxNumSeqs`.

Chat stream (`src/capi/vllm_c.cpp` `vllm_chat_stream`, `StripSseFraming`; `src/vllm/entrypoints/openai/serving_chat.cpp`; `include/vllm/entrypoints/openai/serving_utils.h`):

- The callback runs on the calling thread and pulls from that request's own collector.
- Each data frame is delivered without its SSE framing. Empty payloads and `[DONE]` are not delivered.
- After the last frame native calls the callback once more with an empty text and `finished = true`.
- With `VT_SERVER_SSE_PING_S` set to a positive number in the process environment, native emits the comment frame `":\n\n"` each time that many seconds pass without output, also during prompt processing. The callback receives it as `":"`. Returning `Stop` there aborts the request.
- On `Stop`, native queues an abort for the request and returns at once; it does not wait for the runner.
- The chunk with `finish_reason` comes first. With `stream_options.include_usage`, usage follows in its own chunk with empty `choices`.
- `finish_reason` is `tool_calls` whenever a tool call was streamed and the tool choice is not a named one, whatever ended the generation. Otherwise it is the engine's value: `stop`, `length`, `abort`, `error` or `repetition` (`src/vllm/outputs.cpp`).
- The scheduler checks the end-of-sequence token before the length cap (`src/vllm/v1/core/sched/utils.cpp`).
- `max_tokens` above `VT_SERVER_MAX_NEW_TOKENS` is lowered without an error. The variable is read once per process with `atoi`; unset means 4096, and 0, a negative number or text that is not a number switches the cap off.
- A rendered prompt above the byte bound derived from the context is refused with `This model's maximum context length is N tokens...`; the token-level refusal says `...the maximum model length of N` (`src/vllm/v1/engine/input_processor.cpp`). `VT_SERVER_MAX_PROMPT_CHARS` is an optional operator limit, unset by default.
- Separated reasoning is in the field `reasoning`.
- A request may carry `chat_template_kwargs`, an object of extra template variables. The keys `messages`, `tools`, `chat_template` and `tokenize` are refused as an invalid argument (`include/vllm.h`).
- `tool_parser` and `reasoning_parser` names are checked at the first chat call, not at load (`EnsureChatServing`): `unknown tool parser "x" (not a registered parser)`. A null `tool_parser` is detected from the chat template and falls back to `hermes`.

## Goals / Non-Goals

**Goals**

- A provider that an agent can use for a whole session: chat, streaming, tools, cancel, usage, a context window, and overflow reported so compaction can act.
- No blocking of the plugin runtime's workers in any request path.
- Structure and conventions of `qmt-llama-cpp` and `qmt-mrs`, so the next person knows where things are.
- Model-free tests for all provider logic; real-model checks small enough to run on a laptop CPU.
- A crate-local, exact pin for the ABI 30 bindings.

**Non-Goals**

See the proposal. In short: no non-chat operations, no media input, no `reasoning_effort` mapping, no publish lane, no MLX, no native patches.

## Decisions

### D1. Rewrite; do not port the prototype

The audit proposed a minimal port (copy 10 files, fix the drift). The owner asked for a rebuild. The prototype's core choices are also the ones that have to change: it joins native threads in `Drop`, fails requests when the engine is busy, fails a turn when a tool reply might be truncated, reads and enforces caps that the native engine no longer has, and reports no context window. What is worth keeping is listed in D21. The new crate is written against `dev` and the new bindings, with the prototype open for reference only.

### D2. Crate layout

`crates/providers/vllm-cpp`, package `qmt-vllm-cpp`, provider name `vllm_cpp`, `crate-type = ["cdylib", "rlib"]`, `[package.metadata.qmt] type = "native"`, and `[lints] workspace = true` (a new crate has no reason for the opt-out that `qmt-llama-cpp` and `qmt-mrs` carry).

| Module | Holds |
| --- | --- |
| `lib.rs` | `create_factory`, `VllmCppFactory` (`LLMProviderFactory`), `export_native_plugin!` behind `cfg(feature = "native")` |
| `config.rs` | `VllmCppConfig` (serde, schemars, `deny_unknown_fields`), `Device`, validation |
| `model.rs` | `EngineKey`, model resolution, `LoadPlan` (config to `ModelParams`, the derived pool), `SharedEngine`, the factory's single-slot cache |
| `request.rs` | conversation, system prompts, tools and template arguments to the native chat JSON |
| `decode.rs` | `Decoder`: native stream events to `StreamChunk`s; the finish rule of D15 |
| `generation.rs` | the `ChatDriver` seam, the generation thread, the channel, slots, the generation tracker |
| `provider.rs` | `VllmCppProvider`: `ChatProvider`, `CompletionProvider`, `EmbeddingProvider`, `LLMProvider` |
| `error.rs` | `vllm_cpp::Error` to `LLMError` (D16) |
| `live_tests.rs` | `#[cfg(test)]`, ignored, env-gated real-model tests, as in `crates/providers/llama-cpp/src/live_tests.rs` |
| `tests/native_plugin.rs` | loads the built cdylib through `querymt::plugin::host::native::NativeLoader` |

Nothing in `crates/querymt` changes. The provider is not built for `wasm32-wasip1`, Python or mobile-ffi.

### D3. Exact bindings dependency

The following is the published baseline. For D24 the draft may use a full Git revision of `querymt/vllm-cpp-rs`, with `default-features = false`, `bundled`, `hf` and the opt-in embedded mode. Pin both crates in the lockfile. Do not publish without the owner's approval.

```toml
vllm-cpp = { version = "=0.0.3-pre.2", default-features = false, features = ["bundled", "hf"] }
```

The registry packages include the ABI 30 sources. The lockfile pins checksums for both crates. No Git checkout or optional Triton assets are needed.

The dependency is crate-local, like `llama-cpp-2` in `qmt-llama-cpp`, and not optional: the crate has no build without it. No workspace dependency is added or changed, so the wasm providers build for `wasm32-wasip1` exactly as before. Reasons:

- The exact prerelease avoids moving to an untested native implementation. Earlier ABI 17 releases are unsuitable for overlong agent histories.
- `default-features = false` with `bundled` and `hf` is the bindings' default set written out, so a later default change does not silently alter the build. `serde` is not enabled: the provider serializes its own JSON and calls `chat_stream_json`.

Before the initializer and optional detector in D24-D25 the provider uses only: `ModelParams` with its setters and getters, `Engine::load_with_params`, `Engine::chat_stream_json`, `StreamEvent`, `StreamControl`, `StreamOutcome`, `Device`, `Toggle`, `HuggingFaceModel`, `Error`, `HuggingFaceError`, `abi_version`, `expected_abi_version` and `version`. It does not depend on `vllm-cpp-sys` directly and does not match native error codes. Everything it assumes about native text (D12, D15, D22) is asserted by a live test, so a re-pin that changes it fails a named test instead of changing behaviour silently.

### D4. Cargo features, one per backend

```toml
[features]
default = ["native"]
api = ["querymt", "querymt/tracing"]
native = ["api", "querymt/native-plugin"]
cuda = ["api", "vllm-cpp/cuda"]
cuda-cutlass = ["cuda", "vllm-cpp/cuda-cutlass"]
vulkan = ["api", "vllm-cpp/vulkan"]
metal = ["api", "vllm-cpp/metal"]
rocm = ["api", "vllm-cpp/rocm"]
```

This is the shape of `crates/providers/llama-cpp/Cargo.toml`. CPU is the build without a backend feature. `cuda-cutlass` is opt-in and uses external CUTLASS 4.5.0+ headers to build FlashAttention-2. Warn at a CUDA load without it. Not forwarded: `mlx` (native corruption), `triton-aot`, `diarization`, `system`, `dynamic-link`.

The backend features are forwarded and nothing more. The earlier G4 CUDA result does not cover the new Vulkan, macOS Metal, AMD ROCm and Orin Nano CUDA gates (D27). `--all-features` cannot build this crate, and `cuda` needs `VLLM_CPP_CUDA_ARCHITECTURES` at build time. Every command in the tasks and in CI names its features. The docs say all of this.

`device` (config) has `auto` (default), `cpu` and `cuda`, mapping to the bindings' `Device`. `auto` is the default because it is the only way to reach Vulkan, Metal and ROCm, and because it is what the build feature means in `qmt-llama-cpp`: build with a backend, get that backend. `cuda` is refused at configuration time in a build without `cfg(feature = "cuda")`, before the model is resolved, so a wrong build does not download gigabytes first. The load line reports compiled backends, requested device and native's predicted selection (D27).

### D5. Model configuration and resolution

Keys and rules are in spec `vllm-cpp-model-loading`. Choices behind them:

- `model` is a local path when it exists, otherwise a Hugging Face repository. An existing path always wins, so a local directory is never shadowed by a repository of the same name.
- Parse `hf:owner/repo:file.gguf` and the `hf:owner/repo` alias in the provider. Use `hf-hub` 0.5 without `querymt-provider-common` to avoid a BLAKE3 symbol collision on aarch64. The bindings' `HuggingFaceModel` handles cache-only resolution. Online revision lookup allows two seconds with a complete cached revision and 60 seconds otherwise. Only transport errors allow cache fallback.
- `revision` (draft alias `hf_revision`, mutually exclusive) takes a branch, tag or commit and defaults to `main`; `offline` defaults to `false`. The prototype demanded a 40-character commit and defaulted to offline. That is stricter than every other local provider and makes the first run fail by default. A user who wants a reproducible or air-gapped setup sets `revision` to a commit and `offline = true`.
- Download progress is off (`.progress(false)`): there is no terminal in a plugin.
- A repository is resolved only when no engine for the same reference is loaded (D6). An online resolve costs a Hub call every time, and `from_config` runs once per turn.
- Resolution and load run inside `from_config`, on the blocking pool (see Context).
- The path handed to the engine is the resolved one, not its canonical form: native tells GGUF from a directory by the file extension, and a hub snapshot's files are symlinks to extensionless blobs.
- `system` is `Vec<String>`, read with `querymt::params::deserialize_system_vec` and described with `querymt::params::schema_for_system_prompts`, as in `qmt-llama-cpp`. The entries are joined with a blank line into one system message (`crates/providers/llama-cpp/src/messages.rs` does the same). A cache hint on an entry is ignored: the provider declares no prompt cache.

### D6. One engine per factory, keyed on the reference as written

`VllmCppFactory` holds `Mutex<Option<CachedEngine>>`, the single-slot cache of `LlamaCppFactory::model_cache` and `MistralRSFactory::model_cache`.

`EngineKey` is built from the configuration alone, without the network:

- the model reference: the canonical path when `model` is an existing local path (a local system call), otherwise the repository name and effective filename (independent of spelling), `revision` and `hf_cache_dir`;
- `device`;
- the load options `max_model_len`, `max_num_seqs`, `num_blocks`, `kv_cache_memory_bytes`, `prefix_caching`, `tool_parser` and `reasoning_parser`.

The key retains requested options (including absence), not metadata-derived values. `offline`, `system`, sampling, template arguments, `enable_thinking` and the shared setting `n_threads` are not in it. Apply the shared thread rule of D24 before accepting a cache hit.

`from_config` validates, builds the key and looks it up. On a hit it returns a provider on the cached engine and touches neither the Hub nor the disk beyond the path check. On a miss it resolves the new path, applies the replacement rule below, plans the load and installs the new engine on success. The cache lock is held across resolve and load, so a second open of the same model waits and then finds the engine; this happens on blocking-pool threads.

A branch name such as `main` is therefore resolved once per engine load. A loaded engine keeps serving its snapshot when the branch moves, until the engine is replaced or the process restarts. A user who needs a fixed snapshot sets `revision` to a commit.

`SharedEngine { driver, slots: Arc<tokio::sync::Semaphore>, max_model_len: u32, tracker: Arc<GenerationTracker> }` is held in an `Arc` by the cache, by each provider on that engine, and by each running generation thread. Nothing else holds it. In particular a chat future and a reply stream do not, so the engine is never freed on a runtime worker by a request: its last owner is a provider (destroyed on the blocking pool), the factory or a generation thread.

Under the cache lock in `crates/providers/vllm-cpp/src/lib.rs` (`VllmCppFactory::engine_for`), drop the old entry before measuring free memory or loading the replacement when its engine has only the cache reference. This includes switching from a repository to its cached recipe path. If the new load fails the idle slot stays empty. An engine still held by a provider or generation remains usable; measure with its memory still occupied, warn on replacement and never evict a live owner to make a fit succeed.

### D7. One native path for both chat forms

Both `chat` and `chat_stream` call `Engine::chat_stream_json`. `chat` consumes the same event stream and folds it with `querymt::chat::ChatStreamAccumulator`.

Reasons: `chat_json` cannot be stopped once started, while a stream stops at the next callback; and one decoder, one finish rule and one error path serve both forms. The cost is that media input stays unavailable (native streaming refuses it), which is a non-goal anyway.

The request always carries `"stream": true` and `"stream_options": {"include_usage": true}`.

### D8. Threading: one OS thread per running generation

`chat_stream_json` blocks for the whole generation, so it runs on a dedicated thread (`std::thread::Builder`, named `qmt-vllm-cpp-gen`), as `LlamaCppProvider::chat_stream` and the prototype do. It is not `spawn_blocking`: the provider is also usable as an `rlib` without the plugin runtime, and generations would otherwise compete with model loads and destructors for the blocking pool.

The thread owns an `Arc<SharedEngine>`, its slot permit, a tracker guard and the sending half of the channel. It is never joined. Its panics are caught (`catch_unwind`) and sent as an error. Plugins are built with `panic = "unwind"`, which the host shim already requires.

Two rules for the thread:

- **Spawn can fail.** `std::thread::Builder::spawn` returns an error when the system has no thread to give. The call then fails with `LLMError::ProviderError`, and the permit and the tracker guard are dropped with the closure that never ran, so the slot is free again. The number of threads is bounded by `max_num_seqs`, because the permit lives on the thread.
- **Drop order at the end.** The thread drops its `Arc<SharedEngine>` first, then the permit, and the tracker guard last. If the thread held the last reference, native teardown runs inside that first drop. The factory's wait (D17) ends only when the guard is gone, so it cannot return while teardown is still running.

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
    loop each native event
        N->>T: callback(StreamEvent)
        T->>T: stop requested or tx closed? return Stop
        T->>H: decoded StreamChunks (unbounded send)
    end
    N-->>T: Ok(outcome) or Err
    T->>H: Usage, completed calls, Done, or an error
    T->>T: drop engine, then permit, then tracker guard
    Note over H,T: Cancel: the host drops the stream on a worker. rx closes at once. The thread sees it at the next event, returns Stop, and frees its slot when native returns.
```

### D9. Concurrency: wait for a slot, do not fail

`SharedEngine::slots` has `max_num_seqs` permits. A request acquires an owned permit with `acquire_owned().await` before its thread is spawned. `tokio::sync::Semaphore` is fair (arrival order) and needs no runtime of its own. The engine is loaded with the same `max_num_seqs`.

- Waiting instead of failing: an agent with delegates sends parallel requests as a matter of course. The prototype answered "capacity reached" at once, which turns normal use into provider errors. `qmt-llama-cpp` also makes requests take turns (`hold_generation`).
- The semaphore is needed although native has a queue of its own: a request queued inside native holds a thread and cannot be cancelled before its first event.
- Waiting costs no thread: the wait is an `await` on a runtime worker, which is free for other jobs meanwhile.
- A cancelled waiter is a dropped future: it never gets a thread and never touches the engine.
- There is no queue limit of the provider's own. Waiters are host calls; the host bounds them.
- `chat_stream` returns its stream after the permit is acquired. The time spent waiting is thus part of the call, where the host's cancel still works.
- After a `Stop`, native returns at once and aborts the sequence in the background. The slot is then free while native may still be clearing the sequence, so the next request can spend a short time in native's own queue. This is harmless; the provider's count of running generations stays true.
- Default `max_num_seqs = 1`, range 1 to 64. Native's parameter default is 32. One is the predictable choice for a local model: memory use does not depend on load, the derived pool (D12) stays small, and output does not depend on what else is batched (Metal and CUTLASS runs showed batch-dependent continuations). The upper bound keeps a typo from asking the scheduler for thousands of sequences.

### D10. Cancellation: stop at the next event, never join

The receiver is the only thing a chat future or stream owns. Dropping it closes the channel. The callback checks `tx.is_closed()` and its generation's stop flag (D17) first, on every event including a keep-alive frame (D22), and returns `StreamControl::Stop`. There is no `Drop` that waits. This replaces the prototype's `Drain` and `WorkerStream`, which joined the thread and would hold one of at most four runtime workers until native returned.

Limits, stated in the docs:

- Embedded keepalives default to one second (D24). If an operator disables them, cancellation can wait until the first token. The provider never writes the environment. Keepalives cannot interrupt loading or the wait for a generation slot.
- A cancelled generation keeps its slot until native returns from it.
- `begin_stream` in the native host waits for an item before the agent can cancel. On the first pre-output ping, open with `ResponseMetadata` (in progress, no usage or content). This advances first-chunk timing but not first-token timing. An empty text delta would create a spurious message on tool-only replies; zero usage would misstate cancelled attempts. Metadata selects structured accumulation, so project subsequent deltas and completed items and finish with one `ResponseTerminal` carrying real usage. No ping before output means the original flat stream, including its start errors. The next callback observes the drop; native prefill can continue computing after `Stop` and delay the next request.

### D11. Backpressure: buffer, do not block the native callback

The channel is unbounded (`futures::channel::mpsc::unbounded`, as in `LlamaCppProvider::chat_stream`). The prototype used a 16-slot channel and `blocking_send` inside the native callback.

The callback runs on the generation thread and reads from that request's own collector, so a blocked callback would not stall other sequences. It would still hold the thread and its slot for as long as the host pauses the stream, and a stop could not be seen meanwhile. The unbounded channel avoids both and is the simplest choice.

It is safe because one reply is bounded: native ends a reply at `max_tokens`, at its own output cap (D13) or at the context limit, so the buffer holds at most one reply's events. A consumer that never reads costs that much memory and nothing else.

### D12. Context window and the KV pool

At this pin the context limit and the KV pool are two settings, and the pool decides (see Context). The design therefore sets both.

- **Only fit when omitted.** Keep `n_ctx` in the schema solely to reject it with `use max_model_len`, including through `prune_config_by_schema` (`crates/querymt/src/provider_config.rs`). Explicit positive `max_model_len` bypasses inference and fitting. On a cache miss read the trained text length from the snapshot's `config.json` (including nested `text_config`) or the bindings' native GGUF reader. With missing or ambiguous length, require `max_model_len`.
- **One decision before one load.** In `crates/providers/vllm-cpp/src/model.rs` (`LoadPlan::new`) check `min(trained, 32768)` then only strictly smaller candidates from 16384 and 8192. Never raise a shorter trained length. Select the first that fits the weight and pool estimate plus 1024 MiB (the existing `DEFAULT_FIT_MARGIN_MIB` in `crates/providers/llama-cpp/src/provider.rs`). Store that length in `SharedEngine`, pin it in native, report it to the agent and log explicit/trained/capped/memory-limited origin. No retry. Refuse before loading when none fits or a defensible estimate is unavailable. Explain the missing fact or budget and name `max_model_len` with a smaller explicit example, not a guarantee of success. Keep the native reason for an actual allocation failure.
- **The pool is derived when no pool key is set.** `num_blocks = max_num_seqs * ceil(max_model_len / block_size) + 1`, with `block_size` read from `ModelParams::default().block_size()` (32 at this pin). The added block is the null block. The pool is shared by all sequences, so it scales with `max_num_seqs`. `max_model_len = 8192` with one sequence gives 257 blocks; `2048` with two gives 129. A result that does not fit native's 32-bit field is a configuration error naming `max_model_len`.
- **Two keys override the derivation**: `num_blocks` (passed as it is) and `kv_cache_memory_bytes` (native divides it by the model's bytes per block). Setting both is a configuration error naming both, because native would silently prefer `num_blocks`.
- **`gpu_memory_utilization` is not a key.** Native accepts the value and sizes nothing with it. The docs say that the key does not exist and why.
- **Estimate bytes, not just tokens.** Count ordinary safetensors at file size, and price GGUF tensor blocks by the selected backend's retention and the loader's expansion rules. For ordinary attention, including sliding-window layers priced as full attention, multiply block tokens by layers, KV heads, head width, two (K and V), and the native KV storage width (BF16 by default). Use checked arithmetic. Multiply by the candidate's derived block count. Explicit `num_blocks` or `kv_cache_memory_bytes` is fixed across candidates; verify both footprint and capacity. For other shapes include all known KV groups and recurrent state; if a safe upper bound cannot be established require explicit sizing, never assume a missing dimension costs zero. Native `max_memory_usage_bytes_from_groups` can reject a single-group derivation even at shorter lengths: preserve that reason, suggest `num_blocks` (also legal in recipes) and note its conflict with `kv_cache_memory_bytes`. Do not diagnose this as ordinary memory pressure.
- **Probe the target selected by D27 immediately before fitting.** For CPU use the existing `sysinfo` 0.39 `System::available_memory` after a memory refresh (same crate-local `default-features = false`, `system` feature as `crates/recipes/Cargo.toml`; Linux `MemAvailable`, not total RAM). On Apple silicon and integrated devices such as Orin, count shared RAM once, taking the smaller of available RAM and any reported device free bytes. For a discrete CUDA or ROCm device, expose the selected backend's existing `vt::Backend::DeviceMemoryInfo` via our bindings (`cudaMemGetInfo` / `hipMemGetInfo`); compare resident bytes to free VRAM, not to host RAM or the platform's registration-time total. Check host-side allocations against RAM separately. Vulkan does not implement that probe: use `VK_EXT_memory_budget` via the existing Vulkan SDK only when the chosen physical device and local heap can be identified, subtracting heap usage from budget. If the device probe cannot read free memory, check weights plus reserve against system RAM and use `min(trained, 8192)` for a known model shape. Warn and record that device memory is unknown and `max_model_len` can be raised; this is not a device fit. Never substitute another card's budget. No new GPU library, host API or fit knob. Estimates are snapshots, not reservations.
- `capabilities()` returns `ChatCapabilities::NONE.with_streaming(true).with_options(GenerationOptionSupport { max_tokens: true, reasoning_effort: false }).with_context_window(max_model_len)`. With a set `max_model_len`, `ResolveMaxModelLen` either returns exactly that length or fails the load, so the reported window is the effective one. What native does with a value above the checkpoint's own maximum was not read; G3 (item 9) found that native accepts it (65536 for Qwen3-0.6B, whose maximum is 40960) and serves requests, so the reported window can exceed what the checkpoint was trained for. The docs say so.
- The provider does not count or truncate prompts. Native refuses an overlong prompt, and the provider classifies the refusal: an error whose message contains `maximum model length` or `maximum context length` becomes `LLMError::ProviderResponseError(ProviderFailure::new(ProviderErrorKind::ContextWindowExceeded, message))`. Matching text is the pattern of `crates/providers/ollama/src/lib.rs`; the bindings expose no finer code. The two substrings are constants in `error.rs`, and the live test `real_overlong_prompt_is_a_context_window_error` fails if a re-pin changes the wording.
- The prototype's 200,000-byte request cap is dropped. Native removed that default and derives its byte bound from the context.

### D13. Output cap: sent as given

`max_tokens` defaults to 4096 and a per-request value replaces it. Send it unchanged. D24 removes the independent 4096 native ceiling for embedded use unless an operator supplies a cap.

The first version of this design read that variable, lowered the cap itself and compared usage against the lowered value. The finish rule of D15 no longer needs the cap, so that machinery is gone. No decision of the provider depends on the native cap.

An operator cap can still limit the agent's retry after `length`. Warn at load only for an effective positive native cap, not for the request default. Keep operator variables in the limits section, not in normal setup.

The prototype rejected a request above the cap. Rejecting would fail turns that native would simply have capped.

### D14. Usage

Requested on every call. `prompt_tokens` becomes `Usage::input_tokens`, `completion_tokens` becomes `output_tokens`; the other counts stay 0. Native sends usage in its own chunk after the finish chunk (D22); the decoder holds the finish until the stream ends, so exactly one `StreamChunk::Usage` precedes `Done`. Missing usage is not an error: the reply completes without a usage event and a warning is logged. The prototype failed such a reply; a missing count is not a reason to lose an answer.

### D15. Tool calls and the finish reason

Tools are sent as given, with `tool_choice: "auto"`. Without tools the request has neither field. The decoder accumulates each call by index, emits `ToolUseStart` once id and name are known, `ToolUseInputDelta` per fragment, and decides when the stream ends.

Native sets `finish_reason` to `tool_calls` whenever it streamed a call, also when generation stopped at the output cap or the context limit. The true reason is lost, and the last call's arguments may be cut. The rule that recovers it looks only at the arguments:

```mermaid
flowchart TD
    A[native finish_reason] -->|stop / length| P[pass through]
    A -->|repetition| O[Done other]
    A -->|a value not listed here| U[Done unknown, warning]
    A -->|abort / error| E1[provider failure, unknown_permanent]
    A -->|tool_calls| C{are all arguments complete JSON objects?}
    C -->|yes| T[complete every call, Done tool_calls]
    C -->|no| L[complete the calls with complete arguments, not the others, Done length]
```

- A JSON object is self-delimiting. If a call's arguments parse as a complete object, the model closed it, and a cut can only have removed what came after. Such a call is whole.
- Arguments that are not a complete JSON object mean the reply was cut inside them. The reply ends with `FinishReason::Length`, which is what spec `output-limit-recovery` ("Replies cut off mid-tool-call are length outcomes") expects, and the agent's recovery takes over.
- A reply whose calls are all complete ends as `tool_calls`, also when it was cut after the last call. The calls run, which is the better outcome: nothing of them is missing.
- In a `length` reply the complete calls are still completed and the cut one is not. The agent runs neither, but it answers them differently (a skipped result for a complete call, `INVALID_JSON` for an interrupted one), and the completion is what tells them apart.
- There is no comparison with the output cap or with `max_model_len`, and no branch for missing usage. Comparing with `>=` gave false `length` results when the end-of-sequence token landed exactly on a limit; native checks that token before the cap.
- Malformed arguments in a reply that was not cut also end as `length`. The provider cannot tell the two apart, and the agent's answer to both (an error result with guidance) is the right one. No argument repair is attempted.
- A call to a tool that was not offered is an error.
- `repetition` is native's guard against a looping model. It is neither a model stop nor a limit, so it maps to `FinishReason::Other`. A value this design does not list maps to `FinishReason::Unknown` with a warning, so a re-pin that adds a value does not fail turns.

The rule assumes that native streams a cut call's arguments as they were generated and does not close them itself. G3 records this, and the live test `real_cut_tool_reply_finishes_as_length` asserts it.

Native behaviour is used as it is; this is entry 1 of "Known upstream issues".

### D16. Error classification

| Source | Result |
| --- | --- |
| Configuration: unknown key (direct callers), missing `model` or unavailable trained length without explicit `max_model_len`, value out of range, both pool keys, a reserved template argument, `cuda` without the feature | `LLMError::InvalidRequest`, naming the key |
| Request: attachment, tool-change message | `LLMError::InvalidRequest` (`querymt::chat::reject_tool_changes` for the second) |
| `Error::HuggingFace(CacheMiss)` with `offline = true` | `LLMError::InvalidRequest`, naming `offline` |
| Other `Error::HuggingFace`, `Error::ModelLoad`, `Error::AbiMismatch`, `Error::InvalidConfiguration`, `PathEncoding`, `InteriorNul` at load | `LLMError::ProviderError("vllm_cpp: ...")` with the native diagnostic |
| Any native error whose message contains `maximum model length` or `maximum context length` | `ProviderResponseError`, kind `ContextWindowExceeded` |
| Other `Error::InvalidArgument` during a request, including an unknown parser name and a refused template argument | `ProviderResponseError`, kind `InvalidRequest` |
| `Error::Runtime`, `NativeUnknown`, `UnknownStatus`; native finish `abort` or `error` | `ProviderResponseError`, kind `UnknownPermanent` |
| `Error::InvalidUtf8`, `Error::InvalidNativeOutput`; an event that is not the expected JSON; a stream that ends without a finish reason | `LLMError::ResponseFormatError` with the raw text when there is one |
| Any other `Error` variant (the enum is `#[non_exhaustive]`, so the match has a default arm) | `LLMError::ProviderError("vllm_cpp: ...")` with the error's text |
| The generation thread cannot be started | `LLMError::ProviderError("vllm_cpp: cannot start a generation thread: ...")` |
| Panic on the generation thread | `LLMError::ProviderError("vllm_cpp: generation panicked: ...")` |
| Stopped because the receiver is gone | nothing is sent: nobody is listening |
| Stopped by a factory release while the receiver is still open | `LLMError::ProviderError("vllm_cpp: generation stopped: the provider factory was released")` |

`UnknownPermanent` rather than `UnknownTransient` for runtime failures: a local engine that failed will fail the same way on an immediate retry, and a retry loop on a model that does not fit the GPU helps nobody.

A wrong `tool_parser` or `reasoning_parser` name is not found at open: native checks the names at the first chat call, and every chat then fails as an invalid request that carries native's text. The provider does not probe at open, because the only probe is a chat request, which costs a prompt and a generated token on every load. The docs say when the names are checked.

The prototype turned every failure into `ProviderError(String)`.

### D17. Shutdown and lifetime

The host leaks the library, so code on a generation thread stays valid. What is not covered is process exit while a thread is still inside native code: static destructors and GPU teardown would run under it. `release_factory` waits for provider destructors and cancelled calls, not for threads it does not know.

`GenerationTracker` is created with the factory and shared, as an `Arc`, with every `SharedEngine` that factory loads. It holds the list of running generations, each with its own stop flag, and a `Condvar`. A generation registers when its thread starts and leaves when its guard is dropped.

`Drop for VllmCppFactory`:

1. sets the stop flag of every generation that is registered at that moment;
2. waits until those generations have left, for at most 10 seconds;
3. logs a warning if some remain.

There is no latched flag on the tracker. A provider that outlives its factory keeps its `SharedEngine` and the tracker, and its later generations register with fresh flags that nobody sets. The host contract says such providers stay usable, and a latched flag would stop each of their generations at the first event.

A generation that is stopped by a release while its receiver is still open sends an error before it ends (D16). Without it the host would report a stream that ended without a terminal chunk.

Where the destructor runs: on the blocking pool when the release drops the last reference, which is the normal case. If a `Describe` or `ListModels` call is in flight, the last reference is dropped on a runtime worker and the wait holds that worker, for at most 10 seconds and only during a shutdown. If an open is in flight, the destructor runs when the load ends, on the blocking pool. The race is narrow and bounded, so there is no extra machinery for it; see Risks.

The limit is a constant with a test-only override, so the timeout scenario does not take 10 seconds to test.

The prototype's host patch (stash `252fe51`: wrappers that keep the `Library` alive for providers and streams) is obsolete and is not ported.

### D18. Logging

The `log` crate; the host shim forwards records (spec `native-plugin-abi`, "Plugin log records reach the host logger"). Targets are the module paths under `qmt_vllm_cpp`.

- info: engine load (model path, requested device, compiled backends, native version and ABI, `max_model_len`, `max_num_seqs`, the pool size and whether it was derived, load time); engine reuse; engine freed.
- warn: the native output cap is on (D13); an engine replaced while still in use; a reply without usage; a finish value the provider does not know; generations left at shutdown.
- debug: a request waiting for a slot; start and end of a generation with token counts and duration; a stop observed.
- Never: message content, tool arguments, a Hugging Face token.

Native code writes its own diagnostics to stderr. Routing them through the host logger is not part of this change.

### D19. Packaging and CI

- **Workspace**: `crates/providers/*` is a member glob in the root `Cargo.toml`, so the crate joins the workspace without an edit there. Providers are not in `default-members`, so a plain `cargo build` does not compile native code.
- **hakari**: add `qmt-vllm-cpp` to `[traversal-excludes] workspace-members` in `.config/hakari.toml`, next to the other providers. Then `cargo hakari generate` must leave `crates/workspace-hack` unchanged and `cargo hakari verify` must pass. Without the exclude, hakari would unify the agent stack's host features into a provider build.
- **Cargo.lock**: gains `qmt-vllm-cpp`, `vllm-cpp`, `vllm-cpp-sys`. `hf-hub` 0.5.0 and `cmake` are already locked.
- **CI lane**: a `test-vllm-cpp` job in `.github/workflows/test-providers-native.yml`, modelled on `test-llama-cpp`: `ubuntu-latest`, `cmake` and `build-essential`, cache key `native-vllm-cpp`, `cargo llvm-cov nextest --package qmt-vllm-cpp --lib --tests --features native`, plus a `vllm-cpp` path filter. On pull requests it runs only with the `test-native` label, like the others. It is CPU-only and model-free: no test in the default set downloads or loads a checkpoint.
- **Push lane, decided from G1.** The existing native jobs run on every push to `dev` that touches `crates/querymt/**`, `Cargo.toml` or `Cargo.lock`, on a 4-vCPU runner, and their caches share a 10 GB quota that the workflow already warns about. Native vllm.cpp is large (the review counted 662 `.cpp` files). G1 records a cold build with `CMAKE_BUILD_PARALLEL_LEVEL=4` and the size of the target directory. If the cold build takes more than 30 minutes or the target directory is above 3 GB, the job runs on a push only when the `vllm-cpp` path filter matched, and not for the shared paths. Otherwise it follows `test-llama-cpp` exactly. The numbers and the choice are recorded in the task.
- **Not in the general lanes**: `lint.yml` runs `cargo fmt --all` and the hakari checks and builds no provider; `test-providers.yml` is for the wasm providers. The implementer confirms both and leaves them alone.
- **No publish lane** in this change (non-goal). `publish-llama-cpp.yml` and `scripts/ci-native-changed.sh` are the models for it later.
- **Docs**: a `vllm_cpp` section in `docs/docs/core/available-providers.md`, a commented native entry in `providers.example.toml`, and `CHANGELOG.md` under "Unreleased". The section has the option table, the devices and build features (with the limits of D4), the context and pool model of D12, the optional operator overrides in D24, when parser names are checked, that the host drops unknown keys, and a TOML example that a test parses. The crate has no README of its own, like the other providers.
- **Build environment** (a Linux x86_64 host: Ryzen 9 7950X, 124 GB RAM, RTX 3090 24 GB): the default devShell for CPU; `nix develop .#cuda` (`flake.nix` `devShells.cuda`, CUDA 12 toolkit) with `VLLM_CPP_CUDA_ARCHITECTURES=86` and a separate `CARGO_TARGET_DIR` for the RTX 3090.

### D20. Tests and the seams that make them model-free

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

The factory's cache takes the resolve step and the load step as functions. A test hands it counting stand-ins, so "a cache hit does not resolve" is asserted without a network or a checkpoint. The generation code takes the thread spawner the same way, so a failed spawn can be tested.

Rules for the tests:

- **The host's JSON first.** The configuration group has a test that feeds the JSON the host really builds: `system` as an array with a `{text, cache}` entry, and builder keys removed with the host's `prune_config_by_schema`. A wrong `system` type would otherwise show only in the agent session at the end.
- **Order, not time.** No model-free test asserts a duration; such assertions flake under `llvm-cov`. "The drop does not wait" is asserted as an order: the drop returns while the scripted driver is still blocked, and the test releases the driver afterwards.
- **The scripted driver speaks native's stream.** Its events have the real shape of D22: the finish chunk, the usage chunk, the terminal empty event, and `":"` frames where a test asks for them.

Three layers:

1. **Model-free unit tests** (default set, run in CI): every scenario of both specs that is not marked live. They link the native library but load nothing.
2. **Plugin load test** (`tests/native_plugin.rs`, ignored, needs `QMT_VLLM_CPP_PLUGIN` pointing at the built cdylib): loads it with the host's `NativeLoader`, checks the description, the schema and model listing. No checkpoint.
3. **Live tests** (`src/live_tests.rs`, ignored, need `QMT_RUN_LIVE_VLLM_CPP=1`): `Qwen/Qwen3-0.6B` safetensors at revision `c1899de289a04d12100db370d81485cdf75e47ca`, the checkpoint the bindings' own tests use and verified on CPU, CUDA, Vulkan, Metal and ROCm. About 1.5 GB, public, no token. `QMT_VLLM_CPP_MODEL` overrides it with a local path; `QMT_VLLM_CPP_DEVICE` selects `cpu` (default), `auto` or `cuda`. Without the variable each test prints "skipped" and passes, like the `QMT_RUN_LIVE_*` tests elsewhere.

Qwen3 reasons by default, and native detects its reasoning parser, so a small output cap can be spent on reasoning before any answer text. The live tests therefore set `chat_template_kwargs = { enable_thinking = false }` (D23). That the variable has this name and effect comes from the model's template, not from a run; G3 confirms it.

The live tests are the acceptance tests of the specs' "real model" requirements. The tiny random checkpoint of the bindings (`vllm-cpp/tests/support/tiny_model.rs`) is not used: it cannot answer a question or call a tool.

### D21. What is kept from the prototype, and what is dropped

| Prototype | Decision |
| --- | --- |
| Module split config / factory / messages / response / streaming / worker | Kept in spirit, renamed to the layout of D2 |
| `Decoder` state machine: tool accumulation by index, identity checks, single `Done`, usage before `Done`, nothing after finish | Kept as the reference for `decode.rs`; its tests are rewritten against the stream shape of D22 and the finish rule of D15 |
| Engine cache keyed by load options, not sampling options | Kept, with the reference as written in place of the resolved path (D6) |
| Load from the named path, identity from the canonical path | Kept for local paths (D5, D6) |
| `cuda` refused before model resolution in a non-CUDA build | Kept (D4) |
| Closure seam for model-free worker tests | Kept as a trait (D20) |
| Unknown config keys rejected; JSON schema exported | Kept; the rejection is stated for direct callers only, because the host drops such keys first |
| Hand-written v2 exports (`querymt_plugin_api`, `plugin_factory`, `plugin_init_logging`) | Dropped: `export_native_plugin!` |
| `Engine::builder` and bindings `1179fb3` | Dropped: `ModelParams` and `load_with_params` at `f9e264b` |
| `Drain` / `WorkerStream` joining the native thread in `Drop` | Dropped: blocks a runtime worker (D10) |
| 16-slot channel with `blocking_send` in the native callback | Dropped (D11) |
| Fail at once when `max_num_seqs` requests run | Dropped: wait (D9) |
| Error unless usage proves a tool reply was not truncated | Dropped: incomplete arguments finish as `length` (D15) |
| Blocking chat through `chat_json` | Dropped: cannot be cancelled (D7) |
| 200,000-byte request cap, 64-tool cap, 4 MiB output cap, rejecting `max_tokens` above the cap | Dropped: native bounds the prompt, and the output cap is sent as given (D12, D13) |
| Explicit error for `reasoning_effort` | Dropped: the capability contract says unsupported options are ignored |
| Errors for signed reasoning, opaque items and unfinished tool history | Dropped: such items are not sent, so a session that began on another provider still works |
| `offline = true` by default and a mandatory 40-character `hf_revision` | Dropped (D5) |
| `device = "cpu"` by default | Dropped: `auto` (D4) |
| `response_format` config key | Dropped for now (non-goal) |
| Every failure as `ProviderError(String)`; no context window | Dropped (D12, D16) |
| Host stash `252fe51` (library lifetime wrappers) | Dropped: `dev` never unloads |
| Crate README with build recipes and October findings | Dropped: the docs page |
| Benchmark numbers (67 tok/s on Gemma 4) | Not carried over: measured on a patched native library |

### D22. The native stream as it is

The callback does not receive "one JSON chunk per event". The decoder handles four kinds of event, in this order of checks:

| Event | Handling |
| --- | --- |
| `finished = true` with empty text | The terminal event. The decoder closes the reply: usage if seen, completed calls, `Done`. It is not parsed |
| Text `":"` | A keep-alive frame (`VT_SERVER_SSE_PING_S`). Open once with metadata if still waiting for the first item (D10); never model output. The stop checks of D10 have already run for it |
| A JSON chunk with a `choices` entry | Deltas for text, `reasoning` and tool calls; a `finish_reason` is recorded and held |
| A JSON chunk with empty `choices` and `usage` | Usage is recorded. It arrives after the finish chunk |

Anything else is a response-format error and stops the generation. Deltas that arrive after a finish reason was recorded are ignored.

When native returns:

- `Ok` and not stopped: the terminal event has closed the reply. If no finish reason was recorded, the reply ends with a response-format error instead of a `Done`.
- `Ok` and stopped by the callback: nothing more is sent when the receiver is gone; an error is sent when a release stopped it (D16).
- `Err`: the mapped error (D16).

The provider does not depend on the terminal event alone: if native returns `Ok` without having sent it, the reply is closed the same way at the return.

### D23. `chat_template_kwargs` pass-through

`chat_template_kwargs` is a configuration key: an optional table that is copied unchanged into every request. Native hands it to the chat template as extra variables.

`enable_thinking` is the one shorthand. In `crates/providers/vllm-cpp/src/request.rs` (`build_request`) add its boolean once inside the table; reject conflicting values at open. Leave other keys and unset defaults alone. Send the six optional sampling values only when set, translating `repeat_penalty` to `repetition_penalty` (`src/vllm/entrypoints/openai/protocol.cpp`, `ChatCompletionRequest::to_sampling_params`). Do not imply llama.cpp's last-N penalty window.

- The four keys native refuses (`messages`, `tools`, `chat_template`, `tokenize`) are rejected at open, naming the key. Otherwise every chat would fail later with native's refusal.
- It is not part of the engine identity (D6): it changes requests, not the loaded engine.
- The schema describes it as a free-form object, so the host's pruning keeps its content.
- Mapping the per-request `reasoning_effort` onto template variables stays a follow-up change: it is model-specific and needs its own scenarios.

### D24. Embedded defaults in our bindings

The Linux CPU prototype passed static and shared builds: `#pragma redefine_extname` redirects `getenv` in just `serving_chat.cpp`, `serving_utils.cpp`, `cpu_threadpool.cpp` and `inkling2_loop_ops.cpp`. Mach-O spelling has only a compile probe. Keep the forced include scoped in `vllm-cpp-sys/build.rs` (`build_bundled`); delegate unrelated lookups, add nothing to `std`, export no replacement `getenv` and leave upstream, system builds and other consumers unchanged.

Use the typed initializer in `vllm-cpp` before native use. With no operator variables the native cap is off and keepalives run every second. Respect `VT_SERVER_MAX_NEW_TOKENS`, `VT_SERVER_SSE_PING_S` and `VLLM_CPP_CPU_THREADS` without writing the environment. The first explicit `n_threads` overrides the thread variable until either shared CPU pool has read its setting. Omission alone does not freeze it. Serialize that choice against both readers (`ThreadsFromEnv` and Inkling's `RowPool`); after the first explicit choice or pool read, keep the active count. A different valid request succeeds with a warning naming requested and active counts; an invalid count still fails. Apply this across factories and cache hits.

### D25. Resolve the parser on an engine cache miss

In `LoadPlan::new` pass explicit `tool_parser` through unchanged, including `hermes` and `qwen3` (at most one advisory log per load). Otherwise use our bindings' `DetectToolParser` on the raw template read as native does (`src/vllm/entrypoints/chat_template.cpp`, `LoadChatTemplateFromConfig`): string, default list entry then first, or sibling Jinja under the native fallback rule. For GGUF use one bindings call to the native reader for trained context and `tokenizer.chat_template`. No duplicate marker table or GGUF parser.

Only `hermes` plus literal `<tool_call>` selects `kolibri1`. Missing templates and unmatched input also default to Hermes in native but do not qualify. Specific markers such as `<function=` win. This alias uses the Hermes extractor without lazy structural constraints; `build_request` sends only automatic choice. It does not enforce required/named tools. No probe chat.

### D26. Format 1 recipes, one cached load path

In `crates/recipes/src/document.rs` (`Recipe::parse`, `effective_options`) branch on the parsed factory base; keep `provider.rs` (`runs`) and llama.cpp errors intact. Apply a separate option list in `allowed.rs` (`check_options`) to base and variants. Treat a repository as a snapshot, not an empty GGUF path. Keep file helpers for llama.cpp. Do not link the native engine into CLI or agent recipe code.

**Resolve the file list before downloading weights.** Share `crates/recipes/src/files.rs` (`state_at`, `download_refs_at`) between CLI and agent. On a confirmed pull resolve one revision to one commit. Use its listing, `config.json`, `tokenizer.json`, the optional tokenizer, generation and template companions recognized by `HuggingFaceModel::resolve` and either `model.safetensors` or the index. Fetch and parse the index at that commit first, deduplicate its weight-map shards and verify the referenced files. In `crates/agent-providers/src/recipe_downloads.rs` defer discovery from `start` into the cancellable `run_download` after any provider pin step, before passing the complete missing-file list to the existing downloader. Include discovery in progress and check remaining space before weight transfer. Use the same order in the CLI. A standalone GGUF needs only its file. Listing and readiness stay offline.

**Publish readiness last.** `crates/provider-common/src/hf_files.rs` (`cached_commit`) reads `refs/<revision>`. Fetching by commit does not update that pointer. After verifying the full set in one snapshot, atomically publish the commit for a branch or tag (including implicit `main`); no ref for a commit pin. Do not advance it on failure or cancellation. Use the requested revision explicitly for vLLM, not the llama.cpp fallback to any complete snapshot.

**Display and bind.** In `crates/cli/src/recipes/show.rs` (text and JSON), `commands.rs`, `plan.rs` and `crates/agent-providers/src/ext_recipes.rs` (`recipe_json`), show a snapshot's canonical ref, repository and revision rather than a blank filename. Use the repository identifier for the existing display string where a file is required. Do not infer GGUF metadata or projector files from a snapshot. Preserve the existing standalone file display and all llama.cpp messages.

After `run_recipe_action` in `crates/cli/src/main.rs` and in `RecipeService::resolve` in `crates/agent-providers/src/recipes.rs`, bind the verified directory or extension-preserving file. Emit explicit JSON nulls for `revision`, `hf_revision`, `hf_file` and `hf_cache_dir` in the effective recipe parameters, not in the recipe document. `ResolvedRecipe::params` keeps these in flattened `LLMParams::custom`; `extract_llm_config_values` in `crates/agent-core/src/session/store.rs` excludes only provider/model/name/api_key. SQLite `create_or_get_llm_config` and `parse_llm_params` serialize and read that JSON intact. Runtime `resolve_provider_config` merges with `Overwrite`; the CLI builder likewise inserts explicit values before schema pruning. The four known keys survive as null and deserialize as unset. Verify save, close, reopen and actual factory input. Preserve direct local-path validation and unrelated settings. Keep the session's recipe id separate from the load path. Exclude vLLM in `RecipeService::offers` and refuse explicit `resolve_peer_recipe` requests; no changes to llama.cpp peer behavior.

Example for the public model used by the live checks:

```toml
format = 1
id = "qwen3-06b-vllm"
title = "Qwen3 0.6B"
[provider]
factory = "vllm_cpp"
[model]
ref = "hf:Qwen/Qwen3-0.6B"
revision = "c1899de289a04d12100db370d81485cdf75e47ca"
[config]
max_model_len = 8192
max_tokens = 512
enable_thinking = false
```

### D27. Evidence and limits

Use the bindings' native `ResolveModelDeviceType` on the resolved architecture and requested device before fitting. It predicts what native would select, including queue-creation fallback; it does not measure execution. With a GPU feature and `auto`, warn at load if that answer is CPU and name the architecture. Explicit `cpu` is not fallback. Log requested, compiled and predicted separately. ABI 30 has no post-load text-engine device getter.

Document the pinned backend limits: Metal accepts only `OPTForCausalLM` and `Qwen3ForCausalLM` (`MetalPlatform::supports_model_architecture`); Vulkan requires an eligible compute device with Vulkan 1.1 and 16-bit storage; ROCm needs the matching HIP architecture and a usable runtime. These three require `auto`; unavailable accelerators or failed queue creation can select CPU. CUDA needs the compiled architecture and a working CUDA device; explicit `cuda` refuses fallback. Run each build with just its backend, using strict CUDA on the 8 GB Orin Nano. Prove actual execution with backend-specific dispatch traces or activity attributable to inference, not a build flag, prediction, startup or correct text alone. Record blocked runs or CPU fallback honestly. No upstream, shared host, native plugin ABI, DB, Python, mobile or Wasm provider change.

## Gates for the implementer (original baseline; new gates in tasks 11 onward)

Check these in order, before writing provider logic. Each has a stop condition; on a stop, report and wait.

| Gate | Check | Stop when |
| --- | --- | --- |
| G0 Environment | On the build host: the disk that holds the checkout and the build has at least 40 GB free; the devShell enters; `cargo nextest --version` works (or the fallback is recorded); `git ls-remote https://github.com/querymt/vllm-cpp-rs` still lists `f9e264b925e467a00662ac2b27d3001e70d933b1`, or a successor named by the owner; `git fetch --depth 1 https://github.com/localai-org/vllm.cpp c68008bfb7f804e08ac9e0c4612f67c3e1274330` works in a scratch repository | Less than 40 GB free (it fell from 82 GB to 24 GB within half an hour on 2026-12-20, from unrelated builds, and a later attempt at this revision hit a full disk); either revision cannot be fetched and no successor is named |
| G1 It builds | A skeleton crate (factory that fails every open, `export_native_plugin!`) passes `cargo check -p qmt-vllm-cpp --no-default-features --features native` and `cargo build` of the same. Record a cold build with `CMAKE_BUILD_PARALLEL_LEVEL=4` in an empty target directory (wall-clock time, size of the target directory) and a warm rebuild. Apply the push-lane rule of D19 to the numbers | The bundled native build fails on the stock pin; it needs a patch to native or to the bindings; the submodule cannot be fetched |
| G2 The plugin loads | The built `libqmt_vllm_cpp.so` is listed in a scratch `QMT_HOME/providers.toml` and loaded by an isolated `qmtcode` built from the same checkout (fresh `HOME`, config, database and ports, as in `skills/querymt-dev/runtime.md`): the provider is described and its schema is shown. Never use the running development agent | The host refuses the ABI; loading crashes or hangs; a second provider plugin in the same process conflicts with it (symbol clash with the `llama_cpp` plugin's native code) |
| G3 A small model answers | Through the provider, on CPU, `Qwen/Qwen3-0.6B`: one blocking and one streaming reply. Record every item of the list below | Output is garbled or repeats (the stale-token fault of the October patch); a refusal crashes instead of returning an error; teardown crashes; any of this needs a native patch. No native patch is allowed (decision 0105) |
| G4 CUDA, optional | Only after G3. `nvidia-smi` shows enough free memory on the RTX 3090 (other models are served from this host; do not evict them). Build with `nix develop .#cuda`, `VLLM_CPP_CUDA_ARCHITECTURES=86`, a separate `CARGO_TARGET_DIR`; run the G3 checks with `device = "cuda"` | The card is in use and has less than 6 GB free; the build passes one hour; the build disk falls under 40 GB; output differs from CPU in a way that is not a later-token variation |

G3 records, each with the command and the observed text:

1. The stream of one short reply as the callback sees it: the finish chunk, the usage chunk and its position, the terminal event.
2. The `Error` variant and text of a context refusal through `chat_stream_json`.
3. One tool-call delta, the parser native detects for Qwen3, and the argument text of a call to a tool without parameters.
4. What native streams for a tool call cut by a small `max_tokens`: the finish value, and whether the arguments are left open.
5. The name of the reasoning field, and the effect of `chat_template_kwargs = { enable_thinking = false }`.
6. The stderr auto-fit line with `max_model_len` unset. The provider requires the key, so this one is recorded with a scratch program on the bindings.
7. The load error (variant and text) for `max_model_len = 8192` with `num_blocks = 256`.
8. A prompt above 8,160 tokens answered with `max_model_len = 16384` and the derived pool, and the resident memory after that load.
9. What native does with a `max_model_len` above the checkpoint's own maximum.
10. A run with `VT_SERVER_SSE_PING_S=1`: the `":"` frames, and a cancel during prefill of a long prompt with the time until native returns.
11. The time between `Stop` and the native return during generation (the source says about zero), and that the next request is answered.
12. The error of a first chat with `tool_parser = "nope"`.
13. Exit during a load: quit the isolated host while the first open is still loading, and record whether the process ends cleanly.
14. Whether the process exits with status 0 after a normal session.

If G3 shows that a native fact in this design is wrong, the implementer proposes a spec update before changing a scenario.

## Risks / Trade-offs

- **Prerelease dependencies** may change native semantics. Use exact registry versions and repeat the plugin and model gates on upgrade (D3).
- **Native facts come from source, not from a run.** → G3 records each one before the implementation relies on it, and the live tests keep asserting them across re-pins.
- **Operator overrides** can still cap escalation or disable prefill pings (D10, D13). Even when the callback stops, native compute may delay the next request.
- **A derived pool can be large or too small.** Memory grows with `max_model_len` times `max_num_seqs` and is allocated at load; a model with several KV cache groups needs more blocks than derived. → The load line names the block count; native's load error is passed on; `num_blocks` and `kv_cache_memory_bytes` override; G3 records the memory of one load.
- **Teardown during a load is not covered.** The blocking closure of an open holds the factory, and the host does not wait for a cancelled open. `release_factory` can return while a download or load is still running, and the process can exit under it. `qmt-llama-cpp` has the same exposure. → Recorded at G3 (item 13). Not fixed here: the fix belongs in the host shim, which this change does not touch.
- **The factory destructor can run on a runtime worker.** When a `Describe` or `ListModels` call is in flight at release, the bounded wait of D17 holds one worker. → At most 10 seconds, only during a shutdown. Accepted.
- **Providers that outlive every factory are not stopped at exit.** Their later generations are not known to any release. A new factory also has an empty cache, so an open after a release loads the model again next to an engine that surviving providers still hold. → Accepted; this needs a host that releases providers before the factory, which is the normal order.
- **Drop order on the generation thread.** If the tracker guard were dropped before the engine reference, the factory's wait could return while native teardown still runs. → The order is fixed in D8 and asserted by a test.
- **A wrong parser name fails every chat, not the open** (D16). → Documented; the error carries native's text, which names the parser.
- **Thread spawn can fail.** → The call fails with an error and the slot is freed (D8); tested through the injected spawner.
- **Silent CPU fallback** invalidates an accelerator result. Collect independent evidence on each target (D27).
- **CI cost is unknown.** A cold native build on a 4-vCPU runner, on every push that touches the shared paths, with a cache in a 10 GB quota. → G1 measures a cold build at four jobs, and D19 gives the rule that decides the push lane.
- **A malformed tool call that was not cut is reported as `length`.** → The agent answers it with an error result and guidance, which is also right for that case. Accepted for a rule with one test (D15).
- **A live old engine still consumes memory.** Keep active owners alive; release an idle cache entry before preflight (D6).
- **A moving branch is resolved once per load.** → Documented; `revision` takes a commit (D6).
- **Device prediction is not execution evidence.** Warn when native predicts CPU on an automatic GPU build; verify real dispatch separately (D27).
- **Two native plugins in one process.** `llama_cpp` and `vllm_cpp` both link large C++ runtimes. → G2 loads both and stops on a conflict.
- **A generation thread that never returns** (a native hang) keeps its slot and its engine forever. → Shutdown is bounded at 10 seconds (D17). There is no watchdog in this change.

## Migration Plan

New provider, no existing behaviour changes, nothing to migrate. Rollback is removing the provider entry from `providers.toml`; the crate is not a default member and no other package depends on it.

The two prototype stashes stay untouched until the owner decides (Open Question 2).

## Review disposition (original implementation)

An independent review of 2026-12-20 against commit `bfc8513f`. Each finding was checked against the sources named in Context.

| Finding | Outcome | Why |
| --- | --- | --- |
| 1.1 `system` cannot be a string | Accepted | The builder serializes an array of strings or `{text, cache}` objects; `qmt-llama-cpp` reads it with `deserialize_system_vec`. D5 |
| 1.2 Context model wrong at this pin | Accepted | `ResolveNumBlocks` and `ResolveMaxModelLen` are as described: 256-block fallback, inert `gpu_memory_utilization`, load failure for a pinned length the pool cannot hold. `max_model_len` required, pool derived, `num_blocks` added, `gpu_memory_utilization` dropped. D12 |
| 1.3 Resolve before the cache lookup | Accepted, one change | An online `resolve()` always calls the Hub, and the agent opens a provider per turn. The key is the reference as written. A local path keeps its canonical form in the key: `canonicalize` is a local system call, not a network one. D6 |
| 1.4 Latched stop flag breaks surviving providers | Accepted | The host says providers stay usable after a release and recreates the factory. Per-generation flags, and an error for a stopped generation with a reader. D17 |
| 1.5 Stream shape | Accepted | `vllm_chat_stream` sends a terminal empty event and passes `":"` frames; usage has its own chunk; `repetition` exists; `Error` is `#[non_exhaustive]`. D22, D15, D16 |
| 1.6 Unknown keys are dropped by the host | Accepted | `prune_config_by_schema` runs before `from_config`. The requirement is scoped to direct callers |
| 1.7 Pin `f9e264b`; `Stop` returns at once; callback on the calling thread; default 32; `atoi` | Accepted | All five read as described. D3, D9, D11, D13 |
| 2.1 The cap against output-limit recovery | Accepted | Warning at load and a documented variable. D13 |
| 2.2 Teardown during load | Accepted as a risk | The blocking closure holds the factory and a cancelled open is not waited for. Recorded at G3; the fix is in the host shim, outside this change |
| 2.3 Destructor not always on the blocking pool | Accepted as a correction | The claim is removed from the spec and D17 states where it runs. No machinery: the wait is bounded and happens only at shutdown |
| 2.4 Drop order | Accepted | D8 |
| 2.5 `VT_SERVER_SSE_PING_S` | Accepted | The frame is tolerated, stop is checked on it, the variable is documented. D10, D22 |
| 2.6 CI cost | Accepted | Cold build at four jobs in G1 and a rule for the push lane. D19 |
| 2.7 Parser names checked at first chat | Accepted, documented | "Probe at open" is rejected: the only probe is a chat request on every load. D16 |
| 2.8 Thread spawn can fail | Accepted | D8 |
| 2.9 Backend features never compiled | Accepted | D4 and the docs |
| 3.1 Simpler finish rule, no cap mirroring | Accepted, one part kept | The source does not contradict it: `tool_calls` is set whenever a call was streamed, and the end-of-sequence token is checked before the cap. Kept from the first design: complete calls of a `length` reply are still completed, because `output-limit-recovery` answers a complete call (skipped) and an interrupted one (`INVALID_JSON`) differently. D15, D13 |
| 3.2 `gpu_memory_utilization` as a key | Accepted | Dropped. D12 |
| 3.3 The rest is proportionate | Agreed | The semaphore, the tracker and the seams stay |
| 4 Gates and tests | Accepted | G0, G1 and the G3 list above; the host-shaped JSON test in the configuration group; the model-free cases as scenarios; the cut-tool-reply live test; order instead of time; thinking off through D23 |
| 5.1 Pin on a draft | Agreed | Implement on `f9e264b`; merge order is Open Question 3 |
| 5.2 Publish lane later | Agreed | Its own change, after G3 and G4 and a merged pin |
| 5.3 Default device `auto` | Agreed | D4 |
| 5.4 `max_model_len` required | Accepted | The first design made it optional. Unset means an unreported fit of about 8,160 tokens. D12 |
| 5.5 `max_num_seqs = 1` | Agreed | The derived pool scales with it. D9, D12 |
| 5.6 Smoke model | Agreed | `Qwen/Qwen3-0.6B` at `c1899de`, with thinking off. D20 |
| 5.7 Upstream report with more asks | Answered by the owner | Nothing is filed (decision 0147); the asks are kept as "Known upstream issues". Open Question 1 |
| 5.8 `chat_template_kwargs` now, `reasoning_effort` later | Accepted | D23 |
| 5.9 Stashes | For the owner | Open Question 2 |
| 5.10 More backend features | Agreed | Not in this change; `mlx` not until native is fixed |
| 5.11 Credentials and where the branch lives | Closed | The operator pushes the branch from another host. Not a design question |

## Known upstream issues

Collected for the owner (decision 0147). Nothing here is filed or patched; the provider uses native at the pinned revision as it is.

| # | Native behaviour | Effect on the provider | Our workaround or limit |
| --- | --- | --- | --- |
| 1 | `finish_reason` is `tool_calls` whenever a tool call was streamed, also when the output cap or the context limit ended the generation | The true finish reason of a cut tool reply is lost, and the last call's arguments may be cut | D15: a reply whose call arguments are not all complete JSON objects ends as `length`; complete calls are kept. A malformed call that was not cut also ends as `length` |
| 2 | A chat cannot be cancelled while native processes the prompt; the only stop is the stream callback, which gets no event before the first token | A cancel during a long prefill takes effect at the first token, and the slot stays held meanwhile | D10: `VT_SERVER_SSE_PING_S` (operator-set) makes native send keep-alive events during prefill, so the provider can open the stream and observe its drop on the next callback; this does not guarantee compute cancellation (D10) |
| 3 | The new-token cap is process-wide (`VT_SERVER_MAX_NEW_TOKENS`, default 4096) and lowers `max_tokens` silently | The agent's `length` retry at its ceiling is capped again, so the same tokens are generated twice | D13: a warning at engine load when the cap is on; `VT_SERVER_MAX_NEW_TOKENS=0` documented for agent use; `max_tokens` sent unchanged |
| 4 | No query for the effective `max_model_len` or the pool size of a loaded engine; an unset `max_model_len` is fitted down to the 256-block pool and reported only on stderr | The provider cannot read the window it got | D12: `max_model_len` is required, the pool is derived from it, and the configured value is reported as the context window |
| 5 | `tool_parser` and `reasoning_parser` names are checked at the first chat, not at load | A wrong name loads fine and then fails every chat | D16: the chat error carries native's text and is classified as an invalid request; documented |
| 6 | `gpu_memory_utilization` is accepted and sizes nothing (the profile run is not implemented) | A user expecting vLLM's meaning gets the 256-block default pool | D12: not a configuration key; documented |
| 7 | The header comment of `max_num_seqs` says 8 where `vllm_model_params_default()` sets 32 | None at runtime | The provider sets `max_num_seqs` itself (default 1) |
| 8 | Native streaming refuses processed media before the first event | No image, audio or file input over the stream path | Non-goal: the provider rejects attachments (D7) |
| 9 | MLX returns corrupt text from the second request on; CUTLASS results can differ from plain CUDA and from serial runs | MLX is unusable; CUTLASS trades exact text parity for throughput | D4: `mlx` and `triton-aot` are not forwarded; `cuda-cutlass` is opt-in |
| 10 | Native diagnostics (load fit, warnings) go to stderr only | They bypass the host logger | D18: not routed in this change |
| 11 | Native logs every chat request at INFO on stderr with the rendered prompt (G3) | Message content reaches the host's stderr although the provider never logs it | Documented; operators who capture stderr must treat it as containing prompts |
| 12 | Every load prints a `--gpu-memory-utilization 0.92 ... did NOT size the KV cache` warning, from native's own default; the load error for a too-small pool recommends `gpu_memory_utilization` (G3 items 6, 7) | Noise on every load, and advice that does not apply | Documented: size the pool with `num_blocks` or `kv_cache_memory_bytes` |
| 13 | An aborted request's prefill keeps running after `Stop` returns (G3 item 10) | The next request waits for it, about 9 s for a 13k-token prompt on CPU | Documented with D10 |
| 14 | The CPU backend uses every core unless `VLLM_CPP_CPU_THREADS` is set; `OMP_NUM_THREADS` has no effect (G3) | A local model can take a whole shared host | Documented: set `VLLM_CPP_CPU_THREADS` in the host's environment |
| 15 | A `max_model_len` above the checkpoint's maximum is accepted (G3 item 9) | The reported window can exceed what the model was trained for | Documented; the user picks the value |
| 16 | With `tool_choice: auto` and the `hermes` or `qwen3` parser (the one detected for Qwen3), native applies a lazy structural-tag constraint that does not let the model end after a call (`tool_parsers/structural_tags.cpp`); the model repeats the call until the output cap (G3, task 8.2). A raw completion of the same prompt stops after one call | Every tool reply ends at the cap as `length` (D15 keeps the complete calls); the agent runs none of them and retries | Configuration only, no patch: `tool_parser = "kolibri1"`, native's alias of the Hermes parser outside the structural-tag registry, parses the same syntax without the constraint (one call, `tool_calls`). Documented as the setting for Hermes-format models; the live test `real_tool_round_trip` uses it |
| 17 | Dense Qwen3 GGUF can keep a separate `output.weight` in `[N, K]` layout; its untied-head matmul expects `[K, N]` | The first inference fails or reads the wrong orientation | Refuse that layout at load using bindings metadata and the selected device; use the safetensors checkpoint instead. Tied heads and transposed heads are not refused |

## Open Questions

Only what needs the owner. Every technical question of the first version is decided above.

1. **Upstream reports in `localai-org/vllm.cpp`.** Answered by the owner (decision 0147, amended 2026-12-20): nothing is filed upstream by this work, and the owner alone decides whether anything ever is. The provider uses native as it is. The native behaviours that shape the provider are collected for the owner in "Known upstream issues" below.
2. **The two prototype stashes** (`00020b0f4`, `252fe5147`), unmerged and not in the repository. May both be dropped once the new provider has passed G3? Until then they stay as the reference.
3. **Dependency availability.** The baseline is published. Only the owner can authorize publication of the embedded bindings extension (D3, D24).
