# Proposal

## Why

`llama-cpp-2` on branch `chore/b13435` vendors llama.cpp `b13435`, which adds `--moe-cache-fit`: it picks the MoE cache arguments (experts in RAM, cache size, ubatch, load mode, threads) from free device memory. The `llama_cpp` provider still pins `chore/1_2_0`, so a user with a Mixture-of-Experts model larger than the GPU has to choose `cpu_moe`, `moe_cache_mib` and `n_ubatch` by hand, and the MoE recipes for such models ship without a cache at all. The new branch also breaks the provider's build (`FitExtraModel` lost its struct literal), so the pin cannot move without code changes.

## What Changes

- Pin `llama-cpp-2` to branch `chore/b13435` of `querymt/llama-cpp-rs` and fix the one compile break (`FitExtraModel::new`).
- Add the provider option `moe_cache_fit` (boolean, default `false`, llama.cpp `--moe-cache-fit`). When `true`, the provider runs llama.cpp's MoE cache fit before the model is loaded, and before the layer fit (`fit`):
  - an option that is configured is kept (`override_tensor`, `cpu_moe`, `n_cpu_moe`, `moe_cache_mib`, `n_batch`, `n_ubatch`, `load_mode`, `n_threads`, `n_threads_batch`). "Configured" means the key is present, not "differs from the llama.cpp default";
  - what the fit chose is used by every generation context on the target model, and is logged in one line;
  - it runs independently of `fit`: also with `fit = false`, with `n_gpu_layers` and with a device placement;
  - `fit_margin_mib` is the memory it leaves free on each device.
- Add the provider options `check_tensors` (boolean, llama.cpp `--check-tensors`) and `repack` (boolean, llama.cpp `--repack` / `--no-repack`). Both are part of a loaded model's identity.
- **BREAKING (provider behavior)**: the layer fit counts the compute buffers of a bundled-MTP draft context and its target once, where llama.cpp can share them. A fitted context size with bundled MTP can be larger than before. To get the old estimate, raise `fit_margin_mib`.
- Recipes:
  - a recipe may set `moe_cache_fit`;
  - the Unsloth recipes for GLM-5.3-Flash (4), DeepSeek-V4-Flash-0731 (4) and Qwen3.8 Flash Next (5) set `moe_cache_fit = true`, through a new `moe_cache_fit` key in the generator's model spec;
  - **BREAKING (catalog)**: QueryMT 1.0.0 and 1.1.0 do not know the key and stop listing these 13 recipes until they are updated (accepted by the user);
  - the other MoE recipes stay as they are. `recipes/unsloth/REPORT.md` and `docs/docs/core/recipes.md` say why for each family;
  - the club-3090 converter maps `--moe-cache-fit`, `--moe-cache-mib`, `--moe-cache-cpu-share` and `-cmoe` / `--cpu-moe`, so a mainline entry that uses them is converted instead of skipped.
- Docs: the option table and a "MoE cache fit" section in `docs/docs/core/available-providers.md`, `docs/docs/core/recipes.md`, and `CHANGELOG.md` under "Unreleased".

## Non-goals

- Turning `moe_cache_fit` on by default.
- Choosing `moe_cache_cpu_share`. llama.cpp does not measure it either (`scripts/moe-cache-tune.py` does).
- A MoE cache fit with a speculative sidecar model (`speculative.model`). The option is skipped with a log message, as `fit` is.
- Placing experts in RAM when another tensor override is configured (for example the Qwen4 n-gram table override). llama.cpp treats any override as "placement given"; the provider does not add a heuristic of its own.
- Turning `moe_cache_fit` on in the Qwen4 35B A3B recipes (Unsloth, Swift, GSQ-RCO, club-3090) and the Inkling 2 Mini recipes.
- Exposing `n_outputs_max` / `n_outputs_max_per_seq`, `state_seq_compat_id`, `lazy_size`, `memory_available` and the quantization probe rows. The provider has no use for them yet.
- Sending llama.cpp's own decision log (stderr) through the provider's `log` mode.
- `recipes/club-3090/` content: no club-3090 entry on mainline llama.cpp uses the new flags today, so a converter re-run is expected to change no recipe.

## Capabilities

### New Capabilities

- `llama-cpp-moe-cache-fit`: how the `llama_cpp` provider picks MoE cache arguments from free device memory at load time: the `moe_cache_fit` option, which configured options it keeps, how it composes with the layer fit, and where its choices take effect.

### Modified Capabilities

- `llama-cpp-model-loading`:
  - new requirements for `check_tensors` and `repack`;
  - "Load options are part of a loaded model's identity" gains `check_tensors` and `repack`;
  - "MoE expert cache options": with `moe_cache_fit = true` the fit chooses an unset cache size.
- `model-context-window`: new requirement: the layer fit counts the compute buffers that a linked MTP draft shares with its target once.
- `model-recipes`: new requirement for `moe_cache_fit` as an option a recipe may set. This capability is defined by the in-flight change `add-model-recipes`, which must be archived before this one.

## Impact

- **Cargo packages**:
  - `qmt-llama-cpp` (features `common`, and through it `native`, `metal`, `cuda`, `rocm`, `vulkan`): `Cargo.toml` pin, `src/config.rs`, `src/provider.rs`, `src/context.rs`, and the context call sites in `src/generation.rs`, `src/mtp.rs`, `src/slot.rs`, `src/tools/prefill.rs`. Without `common` the new option is ignored with a warning.
  - `querymt-recipes`: `src/allowed.rs` (one key).
  - Downstream of `querymt-recipes` (checked, not changed): `querymt-agent-runtime`, `querymt-cli`.
- **TOML/JSON config (additive)**: `moe_cache_fit`, `check_tensors`, `repack` in `[providers.config]` / `[agent.parameters]` of a `llama_cpp` provider. The provider's JSON schema gains the three keys.
- **Provider behavior (BREAKING)**: the fitted context size with bundled MTP, as described above.
- **Recipes and catalog (BREAKING for clients up to 1.1.0)**: 13 recipe files, `recipes/catalog.json`, `recipes/unsloth/REPORT.md`, `scripts/recipes/unsloth.py` and three model specs, `scripts/recipes/club3090.py`, their Python tests.
- **Public Rust API (additive)**: `LlamaCppConfig` gains three public fields. It is documented to be built with struct-update syntax (`..LlamaCppConfig::new(model)`), which keeps compiling.
- **Dependencies**: `llama-cpp-2` moves to `chore/b13435` (vendored llama.cpp `b13435`, a nightly tag). No new crate. Not built for `wasm32-wasip1` (native provider).
- **Not affected**: ACP payloads, typeshare types, the Extism plugin contract, the session DB, Python bindings, `querymt-gpui`.
- **Verification limit**: the fit's load-mode choice, the ubatch sizes above the batch size test and the thread choice only happen on CUDA. They cannot be exercised on the maintainer's Apple-silicon machine; the live test for them is gated by an environment variable.
