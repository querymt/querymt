# Design

## Context

See proposal.md - Why. The current state the design builds on:

- **Vendored llama.cpp.** `llama-cpp-sys-2` (fork `querymt/llama-cpp-rs`, branch `feat/bump_llamacpp`, pinned in `crates/providers/llama-cpp/Cargo.toml` at `da7edcb`) vendors llama.cpp 1.1.1 (b12977). Every requested option exists in its C API:

  | CLI flag | C API |
  |---|---|
  | `--load-mode` | `llama_model_params.load_mode` (`enum llama_load_mode`) |
  | `--lazy-mode` | `llama_model_params.lazy_mode` (`enum llama_lazy_mode`) |
  | `-ot` | `llama_model_params.tensor_buft_overrides` (NULL-terminated `{pattern, buft}`) |
  | `--ple` / `--shard` | `common_params_model.shards`, loaded with `llama_model_load_from_splits(paths, n, params)` |
  | `--moe-cache-mib`, `--moe-cache-cpu-share` | `llama_context_params.moe_cache_size` (bytes), `.moe_cache_cpu_share` |
  | `--spec-type draft-mtp --spec-draft-n-max N` | already the provider's `speculative = { type = "mtp", n_max = N }` |

- **`llama-cpp-2` gaps** (fork, `llama-cpp-2/src`):
  - `model/params.rs` `LlamaModelParams` exposes the load mode only through `with_use_mmap` / `with_use_mlock` (a FIXME there asks for direct access). It has no lazy mode setter.
  - Its only override setter is `add_cpu_buft_override(&CStr)`. That is CPU-only, and it stores a *borrowed* pointer whose lifetime the caller must guarantee.
  - `fit_params(model_path: &CStr, …)` takes one path, always passes `extra = nullptr`, and clears `buft_overrides` before fitting. Preset overrides would be wiped.
  - `model.rs` has `LlamaModel::load_from_file` only, with no split-list loader.
  - `context/params/get_set.rs` has no MoE cache setters.
  - `llama-cpp-sys-2/wrapper_common.cpp` `llama_rs_fit_params` wraps `common_fit_params` with a single path and an opaque `extra`.
- **Provider** (`crates/providers/llama-cpp`):
  - `config.rs` `LlamaCppConfig` (`deny_unknown_fields`, schemars) holds the options. `SpeculativeConfig.kind: SpeculativeType` (`kebab-case`, only `Mtp`).
  - `provider.rs`:
    - `ModelCacheKey` is the identity of a loaded model.
    - `fit_skip_reason` skips the fit for any `speculative`.
    - `fit_target_params` calls `fit_params`.
    - `load_models` calls `LlamaModel::load_from_file`.
    - `resolve_model_path` / `fetch_hf_model` resolve `model`, using `resolve_hf_model` and `download_hf_model_sync`, which fetch every split part.
  - `context.rs` `ContextSettings` (`from_config`, `apply`, `fit_params`) applies context options at every creation site. It is part of the cache key through `Offload::Fit(FitSettings)`.
  - `mtp.rs` builds the MTP target and draft contexts.
- **Upstream semantics we follow:**
  - `common/common.cpp` `common_fit_apply` fits with the MTP context as `common_fit_extra_model { shares_model = true }` and `cparams.ctx_type = LLAMA_CONTEXT_TYPE_MTP`.
  - `common/fit.cpp` throws `"tensor_buft_overrides already set by user"` only when it reaches layer placement. Context reduction still works with user overrides.
  - `common/speculative.cpp` sets `moe_cache_size = 0` for draft contexts.
  - `src/llama-model-loader.cpp` applies the first override whose regex matches (`regex_search`, then `break`).
- **Related change.** `add-llama-cpp-rpc-mesh-placement` is in flight and touches `placement.rs` and the cache key. RPC devices expose buffer types by name, so they work with `override_tensor` without coordination.

## Goals / Non-Goals

**Goals:**
- Patch the `llama-cpp-2` fork with safe, owned APIs, with no new `unsafe` in the provider.
- Each new option maps 1:1 to a llama.cpp option, with llama.cpp spellings, so commands from model cards translate directly.
- Fit and load behave like `llama-server` with the same flags.

**Non-Goals:**
- Validating override regexes with Rust's regex engine. llama.cpp uses `std::regex` (ECMAScript), a different dialect. See Risks.
- Exposing `--cpu-moe` / `--n-cpu-moe` shortcuts, `--numa`, `--no-host` or the remaining load flags.

## Decisions

### D1: Patch the fork, not a provider-side FFI shim
All gaps are in `llama-cpp-2`, whose `LlamaModelParams` / `LlamaContextParams` keep the raw structs private. A provider-side `extern "C"` shim, as `backend.rs` does for `ggml_set_abort_callback`, cannot reach those fields. So the change adds to the fork, on a branch from the pinned `da7edcb`:

1. `LlamaLoadMode` enum plus `LlamaModelParams::with_load_mode` / `load_mode()`. `with_use_mmap` / `with_use_mlock` keep working on top of it.
2. `LlamaLazyMode` enum plus `with_lazy_mode` / `lazy_mode()`.
3. Owned buffer-type overrides:
   - `LlamaModelParams::add_buft_override(pattern: &str, buft: BufferType)`, which stores a `CString` inside the params so the pointer lives as long as the params.
   - `llama_cpp_2::buffer_types()`, which lists `(name, BufferType)` for each device's default buffer type, as `parse_tensor_buffer_overrides` in `common/arg.cpp` builds its list.
   - The existing `add_cpu_buft_override` stays, for compatibility.
4. `LlamaModel::load_from_splits(backend, &[impl AsRef<Path>], &params)` over `llama_model_load_from_splits`.
5. `LlamaContextParams::with_moe_cache_size(bytes)` / `with_moe_cache_cpu_share(f32)` and getters.
6. Fit:
   - `llama_rs_fit_params` takes `const char * const * paths, size_t n_paths` and an optional extra model described by plain data: paths, `shares_model`, and the draft `llama_context_params`. The C++ side builds `common_fit_extra_model`.
   - `LlamaModelParams::fit_params` gains `paths: &[&CStr]` and `extra: Option<FitExtraModel>`.
   - It no longer clears user overrides. User entries are copied to the front of the output buffer and `mparams.tensor_buft_overrides` points at them, which is upstream's layout.

The provider's git pin moves to the commit that contains these. The local checkout at `/Users/wiking/qmt/llama-cpp-rs` is on `feat/prebuilt` with uncommitted edits. The work goes on a fresh branch from `da7edcb`, and those edits are left alone.

Alternatives:
- (a) Wait for the upstream `utilityai/llama-cpp-rs`: slower, and the fit wrapper is ours anyway.
- (b) Spawn `llama-server`: rejected, the provider is in-process by design.

### D2: Config shape mirrors llama.cpp spellings
- `load_mode` and `lazy_mode` are enums whose serde names are llama.cpp's strings. `mmap+mlock` uses an explicit `#[serde(rename = "mmap+mlock")]`.
- `override_tensor: Vec<String>` in `"<pattern>=<buft>"` form rather than tables. It is copy-pasteable from model cards and llama.cpp docs. It is parsed into `(pattern, buft_name)` at config validation: split at the **last** `=`, because regexes may contain `=` but buffer type names never do.
- `shards: Vec<String>` with `#[serde(alias = "ple")]`. serde's alias accepts either key. Both together are rejected by a custom check, because serde reports a duplicate-field error for aliases only in some formats, so the provider checks explicitly.
- `moe_cache_mib: Option<u32>` and `moe_cache_cpu_share: Option<f32>`, with a validated range.
- `SpeculativeType::Mtp` gains `#[serde(alias = "draft-mtp")]`.

Alternative: a table form `{ pattern, buffer }` for overrides. It is clearer but diverges from every published command. It can be added later as an untagged alternative.

### D3: Validation order
At `LlamaCppProvider::new`, before any download:
1. Parse-level errors are raised by serde: unknown enum values, a missing `=`, an empty side.
2. Semantic checks run next to `resolve_lora_paths`: `lazy_mode = on` with a non-mmap `load_mode`, the `moe_cache_cpu_share` range, and `shards` + `ple`.
3. Shard refs are parsed and checked without network, then the shards are downloaded (they are small or optional to the user), then `model`. This matches the existing LoRA-first ordering.
4. Buffer type names are checked after the backend is initialized and before the model loads. Devices are known only then.

### D4: Shard references are always files
Add `querymt_provider_common::parse_file_ref(raw) -> Result<ModelRef, ModelRefError>`:
- local path;
- `hf:<owner>/<repo>:<path>`;
- `<owner>/<repo>:<path>`, with the selector always `HfSelector::File`, never `Tag`, whatever its extension.

Shards are fetched with the existing `download_hf_file_sync` (single file, pinned revision when known). They are not split-expanded: a shard is one file by definition. The provider's `resolve_lora_paths`/`lora.rs` uses the same "never a tag" rule for adapters, so that helper can serve both.

### D5: Split model plus shards loads the first part only
When `shards` is non-empty:
- the provider resolves `model` as today (`resolve_hf_model`, which already pins the commit and lists the parts);
- it downloads only `files[0]`, the first part, which `expand_and_pin` orders first;
- it loads `[first part, shards…]` with `load_from_splits`.

When `shards` is empty, behaviour is unchanged: `download_hf_model_sync` fetches every part, and the model loads with `load_from_file`, which discovers standard split names by itself. A local `model` path that is a later part maps to its first part with `split_parts`, as the HF path does.

llama.cpp itself validates that the combined files form a consistent model (split count, tensor completeness). Its failure surfaces as an error naming `model` and `shards`.

### D6: Fit runs with bundled MTP; sidecar still skips
- `fit_skip_reason` changes its `speculative` arm to `speculative.model.is_some()` ("a speculative sidecar model is configured").
- For bundled MTP, `fit_target_params` builds the MTP draft context params as `mtp.rs` does (`with_context_type(Mtp)`, `n_rs_seq = 0`, MoE cache 0) and passes them as the extra model with `shares_model = true`.
- The fit's draft context must match what `mtp.rs` creates at generation time, otherwise the measurement is wrong. So one function builds both: `ContextSettings::mtp_draft_params(&self)`, used by the fit and by `mtp.rs`.

Sidecar fitting needs a second model's paths and placement on `main_gpu`, which upstream fits differently (`shares_model = false`). It stays out of scope.

### D7: Fit keeps user overrides; failure falls back like upstream
- With configured `override_tensor`, `fit_target_params` passes params that already carry the overrides.
- The patched `fit_params` (D1.6) keeps them. Upstream may then reduce the context, or fail with `COMMON_PARAMS_FIT_STATUS_FAILURE` when layers would have to move.
- The provider's existing `FitError::Failure` branch already loads with the unfitted params. Those now include the overrides.
- The warning message names overrides as the likely reason when they are set.
- `fit_skip_reason` does not gain an override arm, because upstream runs the fit.

### D8: Identity and context plumbing
- `ModelCacheKey` gains `load_mode`, `lazy_mode`, `override_tensor: Box<[(String, String)]>` (parsed, in order) and `shard_paths: Box<[PathBuf]>` (resolved, in order).
- `target_model_params` and `fit_target_params` apply load mode, lazy mode and overrides. `load_models` chooses `load_from_splits` when `shard_paths` is non-empty.
- `ContextSettings` gains the two MoE fields. They are applied in `apply` for target contexts only. The MTP draft builder sets them to 0. Because `ContextSettings` is already inside `FitSettings`, a fitted model's identity includes them automatically. An unfitted model's contexts are created per provider from its own config, so no reload is needed.
- The sidecar model ignores `override_tensor`, `shards` and `lazy_mode`. These describe the target's files. It uses `load_mode` only, as upstream's `common_base_params_to_speculative` does.

```mermaid
flowchart TD
  A[LlamaCppProvider::new] --> B[serde parse + semantic checks D3]
  B --> C[parse/download shards D4]
  C --> D{shards empty?}
  D -- yes --> E[fetch all split parts]
  D -- no --> F[fetch first part only D5]
  E & F --> G[backend init; validate buffer type names]
  G --> H{fit runs? D6}
  H -- yes --> I[fit_params paths=model+shards, extra=MTP ctx, preset overrides D7]
  H -- no --> J[target params: load/lazy mode + overrides]
  I --> K{load_from_splits if shards else load_from_file}
  J --> K
  K --> L[contexts: ContextSettings.apply incl. MoE cache; MTP draft ctx w/o cache]
```

## Risks / Trade-offs

- **[Risk] Override regexes are checked only by llama.cpp.**
  - An invalid ECMAScript regex makes `std::regex` throw during model load. `llama_model_load` (`src/llama.cpp`) catches `std::exception`, so the load fails rather than aborting. The only report is a generic load failure in llama.cpp's log.
  - Mitigation: validate each pattern in the fork's `add_buft_override` by constructing `std::regex` in a small `extern "C"` helper that returns an error, so the provider reports `override_tensor[<i>]` with the message before loading.
- **[Risk] llama.cpp warns that CPU overrides with mmap may be slower** (`llama_model_loader` "consider using --load-mode none"). For engram-style lazy tensors mmap is required. This is documented guidance, not something the provider enforces.
- **[Risk] Turning the fit on for bundled-MTP models changes their behaviour.** Their `n_ctx`, offload, reported window, and the serialization of generations (`GenerationGate`) all change.
  - Mitigation: `fit = false` restores the old behaviour. Called out in docs and the changelog.
  - It brings the provider in line with `llama-server`, and the previous default (a 512-token context) was rarely what users wanted.
- **[Risk] Fork drift.** The fork carries more local API.
  - Mitigation: keep each addition small and upstreamable (D1 items 1–5 are generic). Track a PR to `utilityai/llama-cpp-rs`. The fit wrapper is fork-specific already.
- **[Trade-off] Fetching only the first part with `shards`** means a user who lists a shard *in addition to* the regular parts must list those parts too. This matches llama.cpp's `--shard` (exact path list) and keeps the rule simple. The error from llama.cpp names `model` and `shards`.
- **[Risk] Fit with shards needs every path to read memory sizes.**
  - D1.6 passes the full list.
  - Without the patch, the fit would measure the replaced part instead of the engram. That is why the fit change and shard support ship together.

## Migration Plan

Additive config. No storage, ACP or plugin ABI change (`speculative` and the new keys travel in the existing JSON config string). Rollout:
1. Land the fork commit and move the pin.
2. Ship the provider.
3. Update docs.

Rollback: revert the pin and the provider. Configs using the new keys would then fail to parse (`deny_unknown_fields`) with an error that names the key.

## Open Questions

- Should the fork's API additions also go upstream to `utilityai/llama-cpp-rs` in this change's timeframe? This does not affect the provider, which uses the fork either way.
