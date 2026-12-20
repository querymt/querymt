# Proposal

## Why

QueryMT has two local native providers, `llama_cpp` and `mrs`. vllm.cpp is a third engine with a vLLM-style scheduler (continuous batching, prefix caching, safetensors checkpoints) and CPU, CUDA, Vulkan, Metal and ROCm backends. Its Rust bindings, `querymt/vllm-cpp-rs`, now sit at native ABI 30, which refuses an overlong prompt instead of overflowing a heap buffer. That makes it safe for agent histories that grow.

A prototype provider was written in October. It is parked in two git stashes, was never committed, targets plugin API v2 and the pre-0.0.2 bindings builder, and only ever ran on a patched native library. It does not compile against `dev`. The owner asked for a rebuild from scratch on the latest `dev` and the newest bindings: workable, and a solid base to build on.

## What Changes

- Add the package `qmt-vllm-cpp` in `crates/providers/vllm-cpp`: a native provider plugin named `vllm_cpp` for native plugin ABI 3, exported with `querymt::export_native_plugin!`, built as `cdylib` and `rlib`.
- The provider supports text chat, streaming chat, tool calls, cancellation of both chat forms, token usage and a reported context window.
- It depends on `vllm-cpp` by git revision `d0fdd5330c9ead16c31f5a23b3bdf06b22d29db3` (the top of the ABI 30 stack, native `362df86`), with features `bundled` and `hf`. The pin is one line; it moves to the merged revision, then to `0.0.3-pre`, then to crates.io, without code changes as long as the C API is unchanged.
- Cargo features: `native` (default), `api`, and one feature per backend: `cuda`, `vulkan`, `metal`, `rocm`. CPU needs no feature.
- Configuration keys in `[providers.config]` of a `vllm_cpp` provider (all additive, new provider):
  - model: `model`, `hf_file`, `hf_revision`, `hf_cache_dir`, `offline`;
  - load: `device`, `max_model_len`, `max_num_seqs`, `kv_cache_memory_bytes`, `gpu_memory_utilization`, `prefix_caching`, `tool_parser`, `reasoning_parser`;
  - generation: `system`, `max_tokens`, `temperature`, `top_p`.
- Requests above `max_num_seqs` wait for a free slot. They do not fail.
- A prompt that the native engine refuses for length is reported as `ProviderErrorKind::ContextWindowExceeded`, so the agent's accounting and compaction act on it.
- A reply that native labels `tool_calls` although it was cut at a limit is reported with finish reason `length`. Calls whose arguments are complete are kept; the cut call is not completed.
- CI: a `test-vllm-cpp` job in `.github/workflows/test-providers-native.yml` (CPU, model-free, behind the `test-native` label like the other native providers).
- Workspace: `qmt-vllm-cpp` is added to the hakari traversal excludes; `Cargo.lock` gains `vllm-cpp` and `vllm-cpp-sys`.
- Docs: a `vllm_cpp` section in `docs/docs/core/available-providers.md`, a commented entry in `providers.example.toml`, and an entry under "Unreleased" in `CHANGELOG.md`.
- The prototype is not ported. A short list of its ideas is kept (design D21); its code, its README and the host library-lifetime stash are dropped.

## Non-goals

- Completion, embeddings, transcription, speech, video, NER and diarization. The bindings offer them; the provider returns "not implemented".
- Image, audio or file input. Native streaming refuses processed media at this pin, and the provider streams every request.
- A `reasoning_effort` control. Mapping it to `chat_template_kwargs` is a follow-up.
- Structured output (`response_format`), logits processors, speculative decoding, LoRA, KV transfer and offload configuration.
- Prompt-cache declarations and tool changes inside a conversation.
- An OCI publish workflow (`publish-vllm-cpp.yml`) and prebuilt plugins. This change builds the plugin locally.
- The `mlx`, `cuda-cutlass`, `triton-aot`, `diarization`, `system` and `dynamic-link` features of the bindings. MLX corrupts output from the second request on in native code.
- Windows. Linux x86_64 is verified here; Linux aarch64 and macOS are expected to build but are not verified by this change.
- Gemma 4 GGUF, the October target. Native has no loader for it, and patching native is ruled out.
- Model recipes, catalog entries and benchmarks for `vllm_cpp`.
- Keeping more than one engine loaded per factory.
- Counting prompt tokens before sending. The C API has no chat token counter.
- Any change to `crates/querymt`, the plugin ABI or the host loader.

## Capabilities

### New Capabilities

- `vllm-cpp-model-loading`: how the `vllm_cpp` provider is registered, configured and loaded: model references and Hugging Face resolution, device selection, load options, engine sharing between providers, the reported capabilities and context window, and release at shutdown.
- `vllm-cpp-chat`: how the `vllm_cpp` provider serves chat: the request it sends, streaming and blocking replies, tool calls and cut-off replies, usage, cancellation, waiting for a free slot, error classification and unsupported operations.

### Modified Capabilities

None.

## Impact

- **Cargo packages**: new package `qmt-vllm-cpp` (features `native`, `api`, `cuda`, `vulkan`, `metal`, `rocm`). `querymt-workspace-hack` is expected to stay unchanged (`cargo hakari verify`). No other package changes; `querymt` is used as it is, with its `native-plugin` feature.
- **TOML/JSON config (additive)**: the keys listed above, for the new provider `vllm_cpp` only. Unknown keys are a load error.
- **Public Rust API (additive)**: `qmt_vllm_cpp::create_factory` and the config type `VllmCppConfig`.
- **Provider wire shapes**: none new. The provider emits the existing `StreamChunk` and `ChatOutput` shapes and the existing `ProviderErrorKind` values.
- **Dependencies**: `vllm-cpp` (git, crate-local, `default-features = false`, features `bundled`, `hf`), which brings `vllm-cpp-sys` (CMake build of the bundled vllm.cpp sources, fetched as a git submodule) and `hf-hub` 0.5 (already in `Cargo.lock`). Not built for `wasm32-wasip1`: this is a native-only provider, like `qmt-llama-cpp`.
- **Build requirements**: CMake and a C++ compiler. `cuda` needs the CUDA toolkit and `VLLM_CPP_CUDA_ARCHITECTURES`; `rocm` needs a vendor SDK and `VLLM_CPP_HIP_ARCHITECTURES`; `vulkan` needs the Vulkan SDK.
- **Not affected**: ACP payloads, typeshare types, the Extism plugin contract, the native plugin ABI, the session DB, Python bindings, `querymt-mobile-ffi`, `querymt-gpui`.
- **Not breaking**: nothing existing changes behaviour.
- **Verification limits**: real-model tests download `Qwen/Qwen3-0.6B` (about 1.5 GB) and are ignored unless `QMT_RUN_LIVE_VLLM_CPP=1` is set. CUDA is checked by hand on an RTX 3090. Vulkan, Metal and ROCm are only forwarded as features; this change does not run them.
