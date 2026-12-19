# Design

## Context

See `proposal.md` for the motivation. The facts below were read from this repository, from `/Users/wiking/qmt/llama-cpp-rs` at `b1584f0` (branch `chore/b13435`) and from the vendored llama.cpp `b13435`.

**The new `llama-cpp-2` API** (all behind its `common` feature):

- `LlamaModelParams::fit_moe_cache(self: Pin<&mut Self>, paths, &mut LlamaContextParams, &MoeCacheFitOptions) -> Result<MoeCacheFitReport, MoeCacheFitError>` (`llama-cpp-2/src/model/params/moe_cache_fit.rs`). It applies the choices to both parameter sets in place. On `Err` nothing is changed.
- `MoeCacheFitOptions`: `with_margins`, `with_fit_after`, `with_keep(BitFlags<MoeCacheKeep>)`, `with_draft`, `with_verbose`. `MoeCacheKeep` has `LoadMode`, `Threads`, `ThreadsBatch`, `Ubatch`, `Batch`.
- `MoeCacheFitDraft::mtp()` / `::model(paths)`, `.with_paired(bool)`.
- `MoeCacheFitReport { changed, experts_on_cpu, moe_cache_size, n_batch, n_ubatch, load_mode, n_threads, n_threads_batch }`.
- **Breaking:** `FitExtraModel` is `#[non_exhaustive]`; it is built with `FitExtraModel::new(paths, model_params, context_params)` plus `with_shares_model` / `with_shares_compute`.
- `LlamaModelParams::{with_check_tensors, with_use_extra_bufts}`, `LlamaContextParams::{with_n_outputs_max, with_n_outputs_max_per_seq}`, `llama_cpp_2::memory_available()`, `LlamaModel::lazy_size()`, `LlamaContext::state_seq_compat_id()`, `QuantizeParams::with_dkl_probes`.

**What upstream's `common_moe_cache_fit` does** (`common/common.cpp`, and `docs/moe-cache.md`):

- It returns with nothing changed when: the split mode is tensor parallelism, there is no device, the model has no experts, the model fits with the margin, or no cache fits. Its reasons go to `common_log` (stderr), not to the llama logger.
- "Placement given" is `tensor_buft_overrides[0].pattern != nullptr`: **any** override, not only one for experts. It then keeps the placement and only sizes a cache for what is in host memory.
- "Cache size given" is `moe_cache_size != 0`.
- Ubatch and batch count as given when the keep flag is set **or** the value differs from llama.cpp's default (512 and 2048). Load mode and threads count as given only by the keep flag.
- The ubatch only grows (1024 to 8192), is capped by a given batch size, and never exceeds `n_ctx`.
- The load mode is chosen on CUDA only (`none` or `dio`, so that host experts are in pinned memory).
- Threads are lowered only with a CPU share above 0, on CUDA with one device.
- With `n_ctx == 0` it measures the trained context size.
- It leaves 64 MiB of slack so that `common_fit_params`, run afterwards, sees the model as fitting and returns before its layer-placement step (which throws when overrides are set).

**The provider today** (`crates/providers/llama-cpp`):

- `Cargo.toml` pins `llama-cpp-2` to branch `chore/1_2_0`.
- `src/provider.rs`:
  - `LoadOptions` (load mode, lazy mode, overrides, `CpuExperts`, `no_host`) and `LoadOptions::apply`; `sidecar_model_params` takes only `load_mode` and `no_host`.
  - `Offload::{Fixed, Fit(FitSettings)}`, `fit_skip_reason`, `fit_settings`, `fit_context_params`, `fit_inputs`, `fit_target_params`, `settle_fit`. `fit_target_params` builds `FitExtraModel` with a struct literal: this no longer compiles.
  - `ModelCacheKey` (with `load`, `offload`, `placement`, ...), `ModelCacheKey::target_params`, `ModelCacheKey::is_fitted`, `TargetParams`, `LoadedModels`, `CachedModel { fitted_n_ctx, generation_gate, .. }`, `with_fitted_n_ctx`, `moe_cache_unused_warning`, `fit_failure_warning`, `fit_failed_load_error`.
- `src/context.rs` `ContextSettings`: the single reader of the context options. `n_batch` defaults to `min(n_ctx, DEFAULT_N_BATCH_CAP = 4096)`, not llama.cpp's 2048. `n_ubatch(n_batch, has_multimodal)` returns the configured value, else `n_batch` for a multimodal request, else 512. `mtp_draft_params` sets a cache size of 0. Its doc comment says the fit over-estimates a linked MTP pair by about one draft compute buffer.
- `src/mtp.rs` creates the draft with `LinkedContexts::new`, for bundled MTP and for a sidecar.
- `src/config.rs` `LlamaCppConfig` derives `Default` and documents struct-update syntax (`..LlamaCppConfig::new(model)`); `validate_load_options` holds the checks that need no backend.
- Threads are applied from `cfg.n_threads` / `cfg.n_threads_batch` in `src/generation.rs`, `src/mtp.rs`, `src/tools/prefill.rs` and `src/slot.rs`.

**Recipes:**

- `crates/recipes/src/allowed.rs` `LOAD_KEYS` is the hand-written list of options a recipe may set. A key outside it makes the recipe invalid on that client. `recipe_allowed_options_parse_as_provider_config` (`crates/providers/llama-cpp/src/config.rs`, `mod recipe_tests`) keeps it in step with `LlamaCppConfig`.
- `scripts/recipes/unsloth.py` generates `recipes/unsloth/*.toml` from `scripts/recipes/unsloth/models/*.yml`. `Spec.experts_on_cpu` adds the expert override; `test_unsloth.py` has its own `ALLOWED` set.
- `scripts/recipes/club3090.py` converts mainline llama.cpp entries of club-3090 and skips an entry that uses a flag it cannot map. It has no mapping for a MoE flag.
- `recipes/catalog.json` is built by `qmt recipes pack`; `repository_catalog_is_current` (`crates/recipes/src/catalog.rs`) fails when it is stale.

## Goals / Non-Goals

**Goals:**

- The provider runs upstream's heuristic and adds no placement heuristic of its own, so a later pin picks up upstream's tuning.
- "Configured" has one meaning in the provider: the key is present.
- What the fit measured is what generation creates.
- A fit that fails or changes nothing never makes a load fail that would have worked without it.

**Non-Goals:**

- Routing `common_log` output through the provider's `log` mode.
- A second pass that places experts when another override blocks upstream's placement.
- Measuring the multimodal projector in either fit. `fit_margin_mib` stays the way to leave room for it.

## Decisions

### D1. Pin and compile fix

`crates/providers/llama-cpp/Cargo.toml`: `llama-cpp-2 = { git = "https://github.com/querymt/llama-cpp-rs", branch = "chore/b13435", default-features = false }`, then `cargo update -p llama-cpp-2`. Crate-local dependency, features unchanged. The crate is native only; no `wasm32-wasip1` build is affected.

`fit_target_params` builds the extra model with `FitExtraModel::new(&paths, model_params, context_params).with_shares_model(true).with_shares_compute(true)` (D9).

### D2. One boolean, named like the llama.cpp flag

`moe_cache_fit: Option<bool>` in `LlamaCppConfig`, default unset = `false`.

*Why:* every load option of this provider mirrors a llama.cpp flag by name (`fit`, `cpu_moe`, `moe_cache_mib`, `no_host`), and the docs quote the flag. A user who reads llama.cpp's `docs/moe-cache.md` finds the same switch.

*Alternatives:*
- `moe_cache_mib = "auto"`. Rejected: the fit chooses five things, not the size alone, and a string-or-integer key needs a custom deserializer and a new recipe value type.
- A `[moe_cache]` table (`fit`, `mib`, `cpu_share`). Rejected: it would rename two released keys, which recipes on released clients use.
- On by default. Rejected by the user: it changes what every MoE model larger than the GPU gets.

### D3. "Configured" is "the key is present"

Upstream guesses what the user set from "differs from the default". The provider knows, so it passes keep flags:

| Fit choice | Kept when |
|---|---|
| Load mode (`MoeCacheKeep::LoadMode`) | `load_mode` is set, or `lazy_mode = "on"` |
| Ubatch (`MoeCacheKeep::Ubatch`) | `n_ubatch` is set |
| Batch (`MoeCacheKeep::Batch`) | always |
| Threads (`MoeCacheKeep::Threads`) | `n_threads` is set |
| Batch threads (`MoeCacheKeep::ThreadsBatch`) | `n_threads_batch` is set |
| Expert placement | any override is in the params (`LoadOptions::has_overrides`); upstream's own rule |
| Cache size | `moe_cache_mib` is above 0; upstream's own rule |

- **Batch is always kept.** The provider's default batch is `min(n_ctx, 4096)`. Upstream would treat it as given only when it happens to differ from 2048, so the outcome would depend on `n_ctx`. Keeping it always makes the rule one sentence: the fit never changes `n_batch`, and the ubatch it picks is at most the batch size.
- **`lazy_mode = "on"` keeps the load mode.** On CUDA the fit switches to `none` or `dio`; `validate_load_options` already says that lazy mode on needs a memory-mapped load.
- **`moe_cache_mib = 0` with `moe_cache_fit = true` is rejected** in `validate_load_options`. Upstream reads 0 as "not given", and in the provider 0 means "off"; the two cannot both hold.
- The keep flags are computed by one function from `LlamaCppConfig`, so they can be tested without a model.

*Alternative:* pass no keep flags and let upstream compare with its defaults. Rejected: `n_ubatch = 512` in a recipe (the Swift, GSQ-RCO and club-3090 recipes set it) would count as not set.

### D4. Where the fit runs

A new `MoeCacheFitSettings` in `src/provider.rs`, built by `moe_cache_fit_settings(cfg, placement) -> Option<MoeCacheFitSettings>` and stored in a new `ModelCacheKey::moe_cache_fit` field. It is **not** a variant of `Offload`: the MoE cache fit also runs with `Offload::Fixed`.

`MoeCacheFitSettings` holds: `margin_bytes` (from `fit_margin_mib`, default `DEFAULT_FIT_MARGIN_MIB`), `context: ContextSettings`, `mtp_n_max` (as `FitSettings`), the keep flags, and `n_threads` / `n_threads_batch`. Because it is in the key, every input of the fit is part of the model's identity.

`moe_cache_fit_skip_reason(cfg, placement)` returns the reasons of the spec: a sidecar model, `split_mode = "tensor"`, no `common` feature. `moe_cache_fit_settings` logs them (info, info, warn) and returns `None`.

`ModelCacheKey::target_params` becomes one sequence:

```mermaid
flowchart TD
    A[target_model_params: placement, n_gpu_layers if Fixed, LoadOptions] --> B{moe_cache_fit in key?}
    B -- no --> E
    B -- yes --> C[fit_moe_cache on params + fit context params]
    C -- Err --> C1[warn, params unchanged] --> E
    C -- Ok, changed --> C2[log choices, record FittedMoeCache] --> E
    C -- Ok, unchanged --> C3[info: changed nothing] --> E
    E{Offload::Fit?}
    E -- no --> G[load model]
    E -- yes --> F[fit_params on the same params and context params] --> G
```

- The context params are the ones the layer fit measures (`fit_context_params`: `ContextSettings::fit_params` plus `mtp_target_params` for bundled MTP), with the threads set from the config. Both fits get the same `LlamaContextParams` value, so the layer fit sees the cache size and ubatch the MoE cache fit chose.
- Options: `with_margins(&[margin_bytes])` (upstream repeats the last entry per device), `with_fit_after(matches!(offload, Offload::Fit(_)))`, `with_keep(..)` (D3), `with_draft(MoeCacheFitDraft::mtp().with_paired(true))` for bundled MTP, `with_verbose(false)`.
- A path that is not UTF-8 or holds a NUL byte skips the fit with a warning, as `fit_inputs` does today.
- `ModelCacheKey::gates_generations(fitted_moe)` decides the `GenerationGate`: a configured layer fit (as before, also when it finds nothing), or a MoE cache fit that changed something (`FittedMoeCache` present). A MoE cache fit that is skipped, fails or changes nothing leaves the model as configured, so it does not serialize generations by itself.

*Alternative:* run the MoE cache fit only inside `fit_target_params`. Rejected: `fit` is skipped with `n_gpu_layers` or a device placement, which are the multi-GPU setups the MoE cache is used in.

### D5. Getting the choices to generation

A new `FittedMoeCache { cache_mib: u32, n_ubatch: Option<u32>, n_threads: Option<i32>, n_threads_batch: Option<i32> }`, set only for values the fit changed. It travels like `fitted_n_ctx`: `TargetParams` → `LoadedModels` → `CachedModel` → the provider's config.

`with_fitted_n_ctx` grows into `with_fitted(cfg, fitted_n_ctx, fitted_moe)`:

- `cfg.moe_cache_mib = Some(report.moe_cache_size >> 20)`: rounded down, so the cache is never larger than what was measured.
- The thread counts the fit lowered go to `cfg.fitted` too (not to `cfg.n_threads` / `cfg.n_threads_batch`), so that the MTP draft context keeps the configured ones, as the requirement "MoE cache fit choices apply to generation contexts" asks. The target-context sites read `LlamaCppConfig::target_n_threads()` / `target_n_threads_batch()` (configured, else fitted): `generation.rs`, the MTP target in `mtp.rs`, `tools/prefill.rs` and the kept-context key in `slot.rs`. (Changed during apply.)
- The ubatch is **not** written to `cfg.n_ubatch`. That would make it "configured", and a request with images would then lose the rule "ubatch = batch". It goes to a hidden field `fitted: FittedContext` on `LlamaCppConfig` (`#[doc(hidden)] pub`, `#[serde(skip)]`, `#[schemars(skip)]`), read only by `ContextSettings`. `FittedContext` is a public type with private fields (`n_ubatch`, `n_threads`, `n_threads_batch`) and a `Default`: a field that is not visible outside the crate would make struct-update syntax (`..LlamaCppConfig::new(model)`) fail to compile there (E0451), while an opaque public field keeps it working and still cannot be set from outside. `ContextSettings::n_ubatch` becomes: configured value; else the batch size for a multimodal request; else the fitted value; else 512.

The load mode and the expert override live in the model params and need no carrying. `moe_cache_unused_warning` reads the config after `with_fitted`, so it stays correct.

The cache key is built from the configuration before `with_fitted`, as it is for `n_ctx` today, so a second provider with the same configuration finds the cached model and takes the fitted values from `CachedModel`.

*Alternatives:*
- Pass `FittedMoeCache` to every `ContextSettings::from_config` call (six files). Rejected: more plumbing for the same result, and a missed site would silently create a context without the cache.
- Write the ubatch to `cfg.n_ubatch` too. Rejected: an image with more tokens than the fitted ubatch would fail to decode.

### D6. Failure and "nothing changed"

- `Err(MoeCacheFitError::Failed)`: warn, continue with the params as built. The API guarantees that they are unchanged.
- `Ok` with `changed == false`: info message that names the three causes and says that llama.cpp's own log (stderr) has the exact one.
- `Ok` with `changed == true`: one info message from a pure function `moe_cache_fit_summary(&MoeCacheFitReport) -> String`, for example `MoE cache fit: experts in RAM, cache 9000 MiB, n_batch=4096, n_ubatch=2048, load_mode=none, n_threads=4, n_threads_batch=4`.
- When the layer fit fails after a MoE cache fit that moved the experts, `settle_fit` loads the params with the MoE choices in place (upstream's stated behaviour) instead of rebuilding the unfitted ones. `fit_failure_warning` and `fit_failed_load_error` name `moe_cache_fit` next to `override_tensor`, `cpu_moe` and `n_cpu_moe` as a source of overrides, and `fit_failed_load_error` suggests `moe_cache_fit = true` next to `cpu_moe = true`.

### D7. `check_tensors` and `repack`

Two `Option<bool>` fields in `LlamaCppConfig` and in `LoadOptions`, applied in `LoadOptions::apply` with `with_check_tensors` and `with_use_extra_bufts`, and in `sidecar_model_params` (like `no_host`, they say how a file is read and held, not where the target's tensors go). Being in `LoadOptions` makes them part of `ModelCacheKey`.

`repack` is the positive form, as llama.cpp's flag pair `--repack` / `--no-repack` and its help text. It is exposed because repacked CPU weights cannot be read back, so the MoE cache does not cache their layers (`docs/moe-cache.md`). The provider does not turn it off by itself (see Open Questions).

Neither key is added to the recipe allow-list: no recipe needs them yet.

### D8. APIs that are not used

| API | Why not |
|---|---|
| `n_outputs_max`, `n_outputs_max_per_seq` | The fit measures llama.cpp's defaults and generation creates contexts with the same defaults, so both agree today. Lower limits need a review of every decode site (MTP verifies several tokens per step). |
| `memory_available()`, `lazy_size()` | Upstream's fit already uses both for its load-mode choice. The provider has no decision that needs them. |
| `state_seq_compat_id()` | The provider's checkpoints are restored into the context that made them. |
| `with_dkl_probes` | Quantization; the provider does not quantize. |

### D9. Shared compute buffers in the layer fit

`FitExtraModel::with_shares_compute(true)` for the bundled-MTP draft, because `src/mtp.rs` always links the draft to its target. Upstream counts the larger buffer once only when both contexts report that they can share; otherwise it adds them as before. The doc comment of `ContextSettings::mtp_draft_params` is rewritten: it explains today why the estimate is not tightened.

This is the **BREAKING (provider behavior)** item of the proposal. The fitted context of an MTP recipe can grow by about one draft compute buffer.

### D10. Recipes

**Allow-list.** `("moe_cache_fit", Kind::Bool)` in `LOAD_KEYS` (`crates/recipes/src/allowed.rs`), the same key in `ALLOWED` of `scripts/recipes/test_unsloth.py`, and in the "Load" list of `docs/docs/core/recipes.md`.

**Generator.** `Spec` in `scripts/recipes/unsloth.py` gains `moe_cache_fit: bool = False`, read and type-checked like `experts_on_cpu`. `build` sets `config["moe_cache_fit"] = True` when it is true. The key is written explicitly and not derived from `experts_on_cpu` or the tiers, so the spec file shows the decision.

**Per family** (the reason goes into `recipes/unsloth/REPORT.md` for the Unsloth families and into the recipe paragraphs of `docs/docs/core/recipes.md`):

| Family | Recipes | `moe_cache_fit` | Why |
|---|---|---|---|
| Unsloth GLM-5.3-Flash | 4 | `true` | 103 to 190 GB on one 24 GB GPU, `n_ctx` pinned at 65536, no override: the fit moves the experts to RAM and gives the rest of the GPU to the cache. |
| Unsloth DeepSeek-V4-Flash-0731 | 4 | `true` | Same shape. The `ctx-384k` variant is fitted with its own context size. |
| Unsloth Qwen3.8 Flash Next | 5 | `true` | The experts are already in RAM by an override, so the fit keeps the placement and sizes the cache and the ubatch. `load_mode = "mmap"` is set, so the load mode is kept. Without a GPU the fit changes nothing. |
| Unsloth Qwen4 35B A3B | 4 | not set | The n-gram table override counts as "placement given" upstream and no expert is in RAM, so the fit could never choose anything. It would only cost load time. |
| Unsloth Inkling 2 Mini | 4 | not set | The tiers fit their GPU and `n_ctx` is left to the layer fit. With `n_ctx` unset the MoE cache fit measures the trained context and would move every expert to RAM where today the context is shortened. |
| Swift (UkisAI) and GSQ-RCO (ISTA-DASLab) Qwen4 35B A3B | 14 | not set | Same reason as Inkling: these recipes let `fit` choose the context (measured: all layers on the GPU). |
| club-3090 `qwen4-35b-a3b-dual-udq4km`, `hauhaucs-35ba3b-dual` | 2 | not set | Generated from club-3090 compose files that fit two GPUs and do not use the flag. |

The 13 changed recipes keep their ids, titles and `[requires]`. The caveat of GLM and DeepSeek ("Most weights live in system RAM...") stays true.

**club-3090 converter.** New rows in the flag table of `scripts/recipes/club3090.py`:

| flag | recipe option |
|---|---|
| `--moe-cache-fit` | `moe_cache_fit = true` |
| `--moe-cache-mib N` | `moe_cache_mib` |
| `--moe-cache-cpu-share F` | `moe_cache_cpu_share` |
| `-cmoe`, `--cpu-moe` | an `override_tensor` entry for the expert tensors (the pattern of `EXPERTS_ON_CPU` in `unsloth.py`), because `cpu_moe` is not an option a recipe may set |

A fixture under `scripts/recipes/testdata/club3090/` covers them. Every `*-moecache` entry of club-3090 today uses the engine `llamacpp-club3090-v1.x`, so it stays skipped as "engine not supported" and `recipes/club-3090/` is not regenerated in this change.

**Catalog.** `qmt recipes pack recipes/ -o recipes/catalog.json --name querymt` after the recipes change.

**Old clients.** QueryMT 1.0.0 and 1.1.0 report the 13 recipes as invalid ("recipes cannot set this option") and stop listing them. The user accepted this; `CHANGELOG.md` says it.

### D11. Tests

- **No model, no backend** (default `cargo nextest run -p qmt-llama-cpp --no-default-features --features native`): config parsing and validation, the keep flags (D3), the skip reasons, `MoeCacheFitSettings` in the cache key, `with_fitted` and `ContextSettings::n_ubatch`, the summary line, `LoadOptions::apply` for `check_tensors` and `repack`, the `FitExtraModel` the layer fit builds, and the recipe allow-list test.
- **Small local model** (`#[ignore]`, in `src/live_tests.rs`, gated like the tests there by `QMT_RUN_LIVE_LLAMA_REUSE=1` with `QMT_LLAMA_REUSE_MODEL` and `QMT_LLAMA_REUSE_MTP_MODEL`): a model without experts loads the same with `moe_cache_fit = true`; the MTP fit with shared compute buffers loads and generates.
- **MoE model** (`#[ignore]`, new gate `QMT_RUN_LIVE_LLAMA_MOE=1` with `QMT_LLAMA_MOE_MODEL`, a local Mixture-of-Experts GGUF): the scenarios that need experts. "Fits" uses the model as it is on a machine where it fits. "Larger than the device" sets `fit_margin_mib` from the device's free memory so that the model no longer fits with the margin; the test is skipped with a message when no GPU device is present.
- **Python:** `uv run --with pyyaml --with pytest pytest scripts/recipes`.

## Risks / Trade-offs

- [Upstream marks the MoE cache experimental and `b13435` is a nightly tag] → The option is off by default. Only 13 recipes for models that do not fit any other way turn it on.
- [The fit does up to about a dozen measurement loads; for a 100 GB split model this adds load time] → Opt-in; the provider logs how long the fit took at debug level. Recipes that cannot benefit do not set it (D10).
- [The fit does not measure the multimodal projector, and the cache takes all memory above the margin] → The Unsloth recipes already set `fit_margin_mib` to the projector's size plus 1536 MiB; the MoE cache fit uses the same margin. Documented for hand-written configs.
- [A request with images creates a context of its own, with its own MoE cache and a larger ubatch, next to the kept context] → This exists today with a hand-set `moe_cache_mib`. The live MoE test sends one image request when the model has a projector; a failure there is reported, not fixed in this change.
- [With `lazy_mode` unset (auto) and no `load_mode`, the fit can pick `none` or `dio` on CUDA for a model with on-demand tensors] → Upstream counts on-demand tensors as not loaded (`docs/moe-cache.md`). The recipes with an n-gram table set `load_mode = "mmap"`; the docs tell users of such models to do the same.
- [CUDA-only choices (load mode, large ubatch, threads) cannot be run on the maintainer's machine] → The provider has no branch on the backend; the risk is in upstream's heuristic. The PR records which live scenarios were run and on what.
- [Released clients drop 13 recipes] → Accepted by the user; stated in `CHANGELOG.md` as breaking.
- [A larger fitted context for MTP (D9) could exhaust memory if upstream's sharing test is wrong] → Upstream only shares when both contexts report it; the ignored MTP fit test loads and generates with the fitted size.
- [`fitted` is a hidden field on a public config struct] → It is `#[doc(hidden)]`, skipped by serde and schemars, and its type has no public constructor but `Default`, so struct-update syntax keeps compiling and external code cannot set a fitted value.

## Migration Plan

Three commits, each building and passing its package's tests:

1. Pin, `FitExtraModel` fix with shared compute buffers, `check_tensors`, `repack`.
2. `moe_cache_fit` in the provider, with docs.
3. Recipes: allow-list, generator, specs, regenerated recipes, converter mapping, catalog, docs, changelog.

Rollback: revert in reverse order. Commit 3 can be reverted alone; released clients then list the 13 recipes again after their next catalog refresh.

The catalog rollback does not reach recipes a user saved while running a reader that knows `moe_cache_fit` (`<config_dir>/recipes/<id>.toml`). A reader without the key reports such a file as a problem and skips it, so the catalog recipe with the same id is no longer hidden by it: the id is selectable again but runs without the user's saved settings and variants. Recovery is local: remove the `moe_cache_fit` line from the saved file, or delete the file and save the recipe again, or use a reader that knows the key. The release notes of a rollback say so.

## Open Questions

- Should a recipe that uses the MoE cache also set `repack = false`? It depends on whether llama.cpp's CPU backend repacks the quantization types of the experts in these GGUFs (for example on x86 with AVX2), which needs a run on that hardware. Until then `repack` is a provider option only; allowing it in recipes is a later, additive change.
