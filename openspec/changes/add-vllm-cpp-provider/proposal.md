# Proposal

## Why

vllm.cpp brings continuous batching, prefix caching and local safetensors checkpoints to QueryMT alongside `llama_cpp` and `mrs`. With known memory and model shape, `[providers.config]` needs only `model = "Qwen/Qwen3-0.6B"`. Users can also pull a recipe once and run it offline.

## What Changes

- Add the package `qmt-vllm-cpp` in `crates/providers/vllm-cpp`: a native provider plugin named `vllm_cpp` for native plugin ABI 3, exported with `querymt::export_native_plugin!`, built as `cdylib` and `rlib`.
- The provider supports text chat, streaming chat, tool calls, cancellation of both chat forms, token usage and a reported context window.
- Extend our bundled ABI 30 bindings from the `0.0.3-pre.2` baseline. Use the tested four-source embedded defaults and pin an exact Git revision for the draft until the owner approves a release. The first prefill ping opens the stream with non-content metadata so the agent can cancel before the first token.
- Cargo features: `native` (default), `api`, and one feature per backend: `cuda`, `vulkan`, `metal`, `rocm`. CPU needs no feature.
- Configuration keys in `[providers.config]` of a `vllm_cpp` provider (all additive, new provider):
  - model: `model`, `hf_file`, `revision` (or draft `hf_revision`), `hf_cache_dir`, `offline`;
  - load: `device`, `n_threads` (shared CPU pool), `max_model_len` (optional), `max_num_seqs`, `num_blocks`, `kv_cache_memory_bytes`, `prefix_caching`, `tool_parser`, `reasoning_parser`;
  - generation: `system` (a list of prompts, as the host sends it), `max_tokens`, `temperature`, `top_p`, `top_k`, `min_p`, `seed`, `repeat_penalty`, `presence_penalty`, `frequency_penalty`, `enable_thinking`, `chat_template_kwargs`.
- Honor explicit `max_model_len`. When weights and KV geometry can be estimated, fit an omitted context once before loading, from the trained length capped at 32,768, then smaller 16,384 and 8,192 candidates. Budget weights, KV pool and reserve on the selected device. Release an idle engine before sizing its replacement. Report the pinned window and why it was chosen; warn on predicted CPU fallback with the architecture. Reject `n_ctx` with the correct spelling.
- Avoid repeated tool calls for detected Hermes templates with a literal `<tool_call>` marker. Always honor explicit parsers.
- Accept format 1 recipes for a safetensors snapshot or one standalone GGUF: list, show, pull, check readiness, select variants and run locally without another Hub request. Leave `llama_cpp` validation, messages and behavior intact.
- A loaded engine is reused without resolving the model again, so a turn does not need the network once the engine is loaded.
- Requests above `max_num_seqs` wait for a free slot. They do not fail.
- A prompt that the native engine refuses for length is reported as `ProviderErrorKind::ContextWindowExceeded`, so the agent's accounting and compaction act on it.
- A reply that native labels `tool_calls` although a call's arguments were cut is reported with finish reason `length`. Calls whose arguments are complete are kept; the cut call is not completed.
- Keep the 4,096 request default but remove the second implicit native ceiling and enable one-second keepalives for embedded use. Honor operator overrides without writing the process environment.
- CI: `test-vllm-cpp` in `.github/workflows/test-providers-native.yml` follows the other native providers' model-free CPU checks and `test-native` label.
- Workspace: `qmt-vllm-cpp` is added to the hakari traversal excludes; `Cargo.lock` gains `vllm-cpp` and `vllm-cpp-sys`.
- Docs: a `vllm_cpp` section in `docs/docs/core/available-providers.md`, a commented entry in `providers.example.toml`, and an entry under "Unreleased" in `CHANGELOG.md`.

## Non-goals

- Completion, embeddings, transcription, speech, video, NER and diarization. The bindings offer them; the provider returns "not implemented".
- Image, audio or file input. Native streaming refuses processed media at this pin, and the provider streams every request.
- A `reasoning_effort` control. Mapping it onto template variables is a follow-up; the plain `chat_template_kwargs` key is in this change.
- Structured output (`response_format`), logits processors, speculative decoding, LoRA, KV transfer and offload configuration.
- Prompt-cache declarations and tool changes inside a conversation.
- An OCI publish workflow (`publish-vllm-cpp.yml`) and prebuilt plugins. This change builds the plugin locally.
- The `mlx`, `triton-aot`, `diarization`, `system` and `dynamic-link` features of the bindings. MLX corrupts output from the second request on in native code.
- Windows, upstream patches or issue filing, changes to the shared plugin host, publication and merging this draft.
- Gemma 4 GGUF: native has no loader for it.
- vLLM peer recipes, recipe authoring, implicit matching of bare repositories, catalog entries, benchmarks, an `n_ctx` alias, `max_num_batched_tokens`, `kv_cache_dtype` and llama.cpp-specific tuning.
- Keeping more than one engine loaded per factory.
- Counting prompt tokens before sending. The C API has no chat token counter.
- Any change to `crates/querymt`, the plugin ABI or the host loader.

## Capabilities

### New Capabilities

- `vllm-cpp-model-loading`: how the `vllm_cpp` provider is registered, configured and loaded: model references and Hugging Face resolution, device selection, load options, engine sharing between providers, the reported capabilities and context window, and release at shutdown.
- `vllm-cpp-chat`: how the `vllm_cpp` provider serves chat: the request it sends, streaming and blocking replies, tool calls and cut-off replies, usage, cancellation, waiting for a free slot, error classification and unsupported operations.

### Modified Capabilities

- `model-recipes`: add a provider base, snapshot references, factory-specific options and cache readiness.
- `model-recipe-cli`: explicit selection and download for either vLLM model form.
- `model-recipe-sessions`: local binding and variant selection only; no vLLM peer offers.

## Impact

- **Cargo packages**: new package `qmt-vllm-cpp` (features `native`, `api`, `cuda`, `vulkan`, `metal`, `rocm`). `querymt-workspace-hack` is expected to stay unchanged (`cargo hakari verify`). Extend `querymt-recipes`, `querymt-cli`, `querymt-agent-providers` and, for shared Hub operations, `querymt-provider-common` without enabling any new default features. `querymt` is used as it is, with its `native-plugin` feature.
- **TOML/JSON config (additive)**: the keys listed above, for the new provider `vllm_cpp` only. A direct caller gets an error for an unknown key; the QueryMT host removes unknown keys before the provider sees them, as it does for every provider.
- **Public Rust API**: adds `qmt_vllm_cpp::create_factory` and `VllmCppConfig`. **BREAKING** for Rust callers accessing `ModelSpec.model` directly: `ModelArtifact` distinguishes a file from a snapshot. Recipe documents stay at format 1.
- **Provider wire shapes**: none new. The provider emits the existing `StreamChunk` and `ChatOutput` shapes and the existing `ProviderErrorKind` values.
- **Dependencies**: reuse `sysinfo` 0.39 (`default-features = false`, `system`, crate-local to the new provider) for available system memory. Use the existing accelerator runtimes for device budgets. `vllm-cpp` (pinned, crate-local, opt-in embedded mode, `default-features = false`, features `bundled`, `hf`), which brings `vllm-cpp-sys` (CMake build of the bundled vllm.cpp sources packaged in the crate) and `hf-hub` 0.5 (already in `Cargo.lock`). Not built for `wasm32-wasip1`: this is a native-only provider, like `qmt-llama-cpp`.
- **Build requirements**: CMake and a C++ compiler. `cuda` needs the CUDA toolkit and `VLLM_CPP_CUDA_ARCHITECTURES`; `rocm` needs a vendor SDK and `VLLM_CPP_HIP_ARCHITECTURES`; `vulkan` needs the Vulkan SDK. `--all-features` cannot build the crate.
- **Optional operator settings**: `VT_SERVER_MAX_NEW_TOKENS`, `VT_SERVER_SSE_PING_S`, `VLLM_CPP_CPU_THREADS`. The first explicit `n_threads` can override the thread variable before pool initialization; conflicts warn and keep the active count. No variable required for normal use.
- **Recipe display**: CLI and agent JSON use existing fields to identify snapshots by repository and revision; no new ACP methods or wire fields.
- **Not affected**: typeshare types, the Extism plugin contract, the native plugin ABI, the session DB, Python bindings, `querymt-mobile-ffi`, `querymt-gpui`.
- **Outside the draft**: providers other than `vllm_cpp` keep their behavior, including llama.cpp recipe errors.
- **Verification**: keep live tests opt-in. Require actual inference evidence on Vulkan, macOS Metal, AMD ROCm and CUDA on the 8 GB Orin Nano. Record CPU fallback or missing evidence as such, never as GPU success.
