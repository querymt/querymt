# Design

## Chosen by us

- Use opt-in bundled bindings initialization instead of process environment writes: the host is multithreaded.
- Disable the implicit native cap and default to one-second keepalives: let agent escalation and prefill cancellation work.
- Use one shared `n_threads`: the first request before pool use wins; later disagreements warn instead of breaking a session.
- Fit omitted context once before load for estimable checkpoints: try the trained length capped at 32,768, then smaller 16K and 8K steps. Tools quickly fill 16K but an 8 GB device can run out of memory.
- Reserve 1 GiB like llama.cpp and refuse unknown model shapes: a memory failure may kill the host before an error can be returned.
- Drop an idle cache entry before sizing a replacement to avoid paying for both engines. Keep every live owner working.
- Reject `n_ctx` by name: host pruning would otherwise silently turn a copied llama.cpp limit into an automatic size.
- Accept `num_blocks` in recipes: a model with multiple KV groups can need more blocks even after shrinking the context.
- Use native template detection and GGUF metadata through our bindings, not a second marker table. Only a literal Hermes match gets the auto-call workaround.
- Add only six sampling keys and `enable_thinking` alongside the thread setting: no measured need for scheduler, dtype or llama.cpp-only tuning.
- Extend format 1 per factory, using the existing cache and explicit recipe selection: no second downloader per client, implicit repository matching or authoring work.
- Keep vLLM recipes local: peer offers and remote resolution are not needed to run one locally.
- Warn about predicted CPU selection and name the architecture: a compiled accelerator does not prove execution.

## Context

QueryMT opens a provider for each agent turn. The native plugin host prunes configuration by schema, runs `from_config` on a blocking pool and can drop a cancelled call on a runtime worker. The engine's chat call blocks and cancellation is possible only from its callback. The host does not unload the plugin library or manage its generation threads.

- MLX returns corrupt text from the second request on. The opt-in CUTLASS build can produce different text from plain CUDA and from serial runs. The original device results were measured through the bindings.
- `vllm-cpp-sys/build.rs` asserts on feature combinations (`system` with a backend, `rocm` on macOS) and panics for `cuda` without `VLLM_CPP_CUDA_ARCHITECTURES`. `--all-features` cannot build.

## Goals / Non-Goals

Keep these properties together: fitting and reporting a real window for compaction; prefill cancellation without losing the reply; complete tool arguments and honest finish reasons; ownership through native teardown; warm engine reuse and idle eviction; complete, restartable offline recipes. Model-free tests protect these rules, but only real inference establishes backend support.

The scope is local text chat, not a new inference service. See the proposal for exclusions. No changes to the shared plugin host, native ABI or upstream engine.

## Decisions

### D1-D3. Native package and bindings

`crates/providers/vllm-cpp` exports one ABI 3 factory with `querymt::export_native_plugin!` and also builds an `rlib` for static registration. Keep the ABI 30 bindings pinned together in the provider and lockfile, not in default or Wasm builds. Only the bundled build opts into embedded settings. Keep configuration, loading, request conversion, generation, decoding and error mapping in the plugin; native owns inference and scheduling.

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

Build one backend at a time. `auto` lets native choose and is required for Vulkan, Metal and ROCm. Explicit `cpu` and `cuda` are strict; reject CUDA in a non-CUDA build before downloading weights.

### D5. Model and revision resolution

An existing path wins. Canonicalize it for identity only: a GGUF symlink's target can lack the extension native needs. Normalize `hf:` forms before lookup and reject conflicting filenames. Preserve both revision spellings through schema pruning, but reject setting both.

Use one bindings resolver for offline and online lookup. Online, resolve one revision and pin all its files to that commit. Bound revision lookup to two seconds with a complete cache, 60 otherwise. Only transport failures permit fallback to the complete requested revision with a warning; never conceal HTTP errors. Keep progress off inside the plugin. Avoid linking provider-common here because of the aarch64 BLAKE3 symbol collision.

### D6. Engine ownership

`VllmCppFactory::engine_for` locks one slot across lookup, resolution and load. A hit skips the Hub, metadata reads and allocation. Use the requested model and load options, not inferred defaults or sampling settings. Check shared threads even on a hit. Pin a commit for reproducible loads: a moving branch is resolved only on a miss.

Before preflight release an engine owned only by the slot, even if its replacement later fails. Otherwise account for its occupied memory, warn on replacement and let existing providers and generations keep their references until finished.

### D7. One chat path

`build_request` sends OpenAI-style streaming JSON with usage enabled. Join system texts with blank lines and merge adjacent plain user messages for alternating-role templates. Preserve tool history but not opaque or reasoning items. Reject attachments and tool changes before dispatch. Blocking chat folds the same stream with `ChatStreamAccumulator`, avoiding divergent finish and cancellation behavior.

### D8-D11. Generation, cancellation and backpressure

- **D8:** Run `chat_stream_json` on a dedicated thread, not an async worker or the pool used for loads and destruction. Catch panics. Close the sender, release the engine, then the permit, then the tracker guard so shutdown waits through native teardown.
- **D9:** Acquire a FIFO semaphore permit per engine before spawning. Cancelling a waiter starts nothing. A failed spawn returns the permit; an active call retains it until native returns.
- **D10:** Dropping either chat form closes its receiver without joining. Return `Stop` at the next callback, including a ping. The host waits for a first item, so send in-progress metadata on the first pre-output ping, not artificial text or usage. This selects structured accumulation (D22). Disabling pings can delay cancellation until the first token. Native prefill can continue after `Stop` and delay the next call.
- **D11:** Buffer up to one reply's events in an unbounded channel. Blocking the callback on a paused consumer would hold a slot and delay cancellation. Output and context limits bound the reply.

### D12. Context and KV pool

Native can silently fit an unpinned length to its default pool. Pin both settings so agent admission and compaction use the loaded window. Reject `n_ctx` explicitly through the schema. An explicit `max_model_len` bypasses fitting and may exceed the trained length.

On a miss read trained text length and shape from `config.json` (including `text_config`) or the bindings' GGUF metadata. Use checked arithmetic and choose the first fitting candidate from `min(trained, 32768)`, 16384 and 8192, skipping equal or larger steps. Load once. Missing or ambiguous metadata, unknown host RAM or no fit requires explicit sizing. For an unknown model shape or cache layout, name both `max_model_len` and `kv_cache_memory_bytes`. Preserve native allocation errors and suggest a smaller `max_model_len` when possible.

- Pool blocks: `max_num_seqs * ceil(max_model_len / native_block_size) + 1` for the null block. Reject overflow. `num_blocks` and `kv_cache_memory_bytes` are mutually exclusive fixed overrides; check capacity and footprint. Multiple KV groups may need more blocks even at a shorter length: name `num_blocks`, not just context size. `gpu_memory_utilization` does not size this pool.
- Estimate resident weights from safetensors sizes or the bindings' backend-specific GGUF tensor estimate. Price sliding layers as full attention. Block bytes are block tokens times layers, KV heads, head width, two for K and V, and storage width. Do not guess missing shapes or unsupported layouts.
- Use available RAM for CPU and Apple silicon. For integrated devices count shared memory once using the smaller available reading. For discrete devices check staging against RAM and resident weights, pool and reserve against free device memory. If only device memory is unreadable, check RAM for weights and reserve and pool capacity for `min(trained, 8192)`. Warn that this is not a measured device fit. These estimates are not reservations.

### D13-D16. Reply semantics

- **D13:** Send the per-request token limit or configured default unchanged. Warn on an active operator cap: it can defeat the agent's retry at a higher ceiling.
- **D14:** Native reports prompt and completion tokens separately from the finish chunk. Do not invent reasoning or cache counts.
- **D15:** Native can report `tool_calls` even when cut. Assemble by index, require consistent identity and an offered name. Complete only calls with a whole JSON object. If any call is incomplete, report `length` instead of `tool_calls`, even without usage. Keep complete calls for accounting; the agent does not execute calls on `length`. Neither repair JSON nor infer truncation from token counts.
- **D16:** Match native's `maximum model length` and `maximum context length` diagnostics because no finer code distinguishes overflow. Preserve the native message for compaction. Other invalid requests, including unknown parsers, are not overflow. Runtime failures and aborts are permanent, not immediate retry candidates. Malformed output stops generation; errors do not emit a successful terminal.

### D17. Factory release

A factory tracks its running generations across engine replacements. On release flag only those currently registered, wait at most ten seconds for their guards, and warn if any remain. Notify an open receiver of a release error. Do not latch cancellation: surviving providers must still serve new calls.

### D18-D20. Diagnostics and verification

- **D18:** Report path, ABI, requested and predicted device, compiled backends, pinned window and origin, concurrency and pool source. Never log prompts, tool arguments or tokens from the plugin. Native has separate stderr diagnostics.
- **D19:** Keep the provider outside default builds and hakari traversal. The model-free CPU job follows the native workflow's path and label rules. No publication job.
- **D20:** Exercise production paths with a scripted `ChatDriver`, counted engine loader and failing thread spawner. Use channels for ordering, not elapsed time. Check host schema pruning and the built plugin separately. Opt-in real-model runs cover native framing, tool execution, cancellation, reuse and overflow.

### D22. Native framing

Process content, reasoning and tool deltas, the finish reason, any later empty-choice usage and the empty finished event in order. Close once even if native returns without the empty event. Missing finish is an error. Without a pre-output ping use flat events; after metadata project real structured deltas and completed items and put usage and finish on one terminal. Mixing metadata with flat text alone would lose the reply.

### D23. Template arguments

Keep the free-form table in the schema. Merge `enable_thinking` once; reject conflicts and native-reserved keys before chat. Map `repeat_penalty` to `repetition_penalty`; do not imply a llama.cpp last-N window. Unset sampling keys preserve native defaults. Ignore per-request `reasoning_effort` rather than guessing model-specific template arguments.

### D24. Embedded defaults

Our bindings redirect the three settings with `#pragma redefine_extname` only in `serving_chat.cpp`, `serving_utils.cpp`, `cpu_threadpool.cpp` and `inkling2_loop_ops.cpp`. Delegate other reads. Do not replace process `getenv`, write the environment or change system builds.

Initialize before native use. Honor `VT_SERVER_MAX_NEW_TOKENS`, `VT_SERVER_SSE_PING_S` and `VLLM_CPP_CPU_THREADS`. The first explicit `n_threads` can override the thread variable until either pool reads it. Serialize against both readers. A later conflict warns and keeps the active count; if native latched an unreported default, say so.

### D25. Parser choice

An explicit parser always wins, including `hermes` and `qwen3`. Otherwise use native `DetectToolParser` with the raw GGUF or tokenizer template (string, default list entry then first, or native Jinja fallback). Only `hermes` plus literal `<tool_call>` selects `kolibri1`. This retains the extractor without the repeated-call constraint. An unmatched template also defaults to Hermes but does not qualify. Respect higher-priority markers. No probe generation or forced/named tool choice.

### D26. Format 1 recipes

Validate base and variant options by factory type, not provider alias. A repository snapshot is not a file with an empty name. List and show the canonical repository and revision offline. Leave llama.cpp selection, diagnostics and cache rules unchanged.

After consent and any provider pin, CLI and agent share `discover_vllm_download`. Resolve one commit. For snapshots fetch configuration, tokenizer, available companions and either single weights or the index and its distinct shards. Count discovery in progress, check remaining disk space before weights and preserve cancellation. Standalone GGUF needs one file. Verify completeness before publishing `refs/<revision>` atomically; cancellation or failure cannot replace a working ref. Commit pins need no ref.

On selection and resume, bind the cached directory or extension-preserving filename and override inherited `revision`, `hf_revision`, `hf_file` and `hf_cache_dir` with JSON nulls. This avoids a Hub lookup without weakening direct local-path validation. Persist the recipe id and variant separately. Do not offer or serve vLLM recipes to peers.

### D27. Backend evidence

Native device prediction is not observed execution. Warn with the architecture when `auto` predicts CPU in a GPU build. ABI 30 has no post-load text device getter. Metal accepts only `OPTForCausalLM` and `Qwen3ForCausalLM`; Vulkan needs Vulkan 1.1 compute and 16-bit storage; ROCm and CUDA need matching architectures and runtimes. Confirm inference with backend dispatch or attributable device activity. Report CPU fallback and unverified devices separately.

## Risks / Trade-offs

The host keeps native libraries loaded, but a cancelled open can still be loading at shutdown. A factory destructor can hold a runtime worker for the bounded wait. A hung native call retains its engine and slot; there is no watchdog. Recheck native diagnostics, ABI, plugin coexistence and live behavior when updating bindings.

## Migration Plan

No session migration. Remove the provider registration to stop using it. Recipe documents retain format 1; Rust consumers of `ModelSpec.model` must distinguish a file from a snapshot.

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
| 18 | CUDA quantized matmul lacks kernels for IQ3_S, IQ1_M and MXFP4 (source audit, not a CUDA runtime test) | Retained weights can reach a CPU fallback that cannot read CUDA pointers | Reject these types on CUDA before loading, except a gather-only token table when `output.weight` is separate. A file that would have expanded and run may also be refused |

## Open release questions

- The owner decides when to publish the bindings and replace the draft Git pin. Upstream issue filing and patches remain outside this change.
