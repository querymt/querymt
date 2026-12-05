## Why

Current models need llama.cpp load options the llama-cpp provider cannot set. Unsloth's recommended Qwen4-35B-A3B command is:

```
--spec-type draft-mtp --spec-draft-n-max 2
-ot per_layer_token_embd=CPU --load-mode mmap --lazy-mode on
--ple <engram file> --moe-cache-mib <N>
```

These options keep the n-gram embedding table ("engram") on SSD. They also swap in a different engram precision and cache CPU-resident MoE experts on the GPU. The provider can express only the speculative decoding part today. Even that part disables the memory fit, so an MTP model loads without a fitted context size or layer offload. The vendored llama.cpp (1.1.1, b12977) already implements all of these options. The gap is in `llama-cpp-2` (our `querymt/llama-cpp-rs` fork) and in the provider's config.

## What Changes

- New provider options in `[providers.config]` / `[agent.parameters]` for `llama_cpp`:
  - `load_mode`: `auto` | `none` | `mmap` | `mlock` | `mmap+mlock` | `dio` (llama.cpp `--load-mode`).
  - `lazy_mode`: `on` | `auto` | `off` (llama.cpp `--lazy-mode`). `on` is rejected with a load mode that does not memory-map.
  - `override_tensor`: list of `"<tensor name regex>=<buffer type>"` (llama.cpp `-ot`), for example `["per_layer_token_embd=CPU"]`. An unknown buffer type fails the load with the available names.
  - `shards` (alias `ple`): extra GGUF files loaded with the model, in order (llama.cpp `--shard` / `--ple`). Entries are local paths or Hugging Face file refs of any extension, for example `hf:unsloth/Qwen4-35B-A3B-GGUF:engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file`.
  - `moe_cache_mib`: GPU cache in MiB for CPU-resident MoE experts (llama.cpp `--moe-cache-mib`), default unset (disabled). Also `moe_cache_cpu_share` (0–1, llama.cpp `--moe-cache-cpu-share`).
- With `shards` set, the provider loads `model` plus exactly the listed shards. For a split `model`, later parts that `shards` replaces are no longer downloaded.
- `override_tensor`, `shards`, `load_mode` and `lazy_mode` become part of a loaded model's identity. Changing any of them reloads the model.
- Speculative decoding with bundled MTP tensors no longer skips the memory fit. The fit measures the MTP context with the target model, as `llama-server` does. A configured sidecar draft model still skips it.
- The fit keeps user `override_tensor` entries and may still reduce the context size. When the model fits only by moving layers, the fit fails with a warning and the configured overrides are used, as in llama.cpp.
- `speculative.type` also accepts llama.cpp's spelling `draft-mtp` for `mtp`. `--spec-draft-n-max 2` is already `speculative.n_max = 2`.
- `llama-cpp-2` fork additions:
  - load and lazy mode setters;
  - tensor overrides with owned patterns and any buffer type;
  - `LlamaModel::load_from_splits`;
  - MoE cache context params;
  - a fit that takes several model paths, an extra (MTP) context and preset overrides.

No existing option changes meaning. All new options default to unset, which keeps llama.cpp's defaults and today's behaviour. The one exception is the fit now running with bundled MTP.

## Non-goals

- Model recipes or presets, and any querymt-gpui UI for editing these options (separate change).
- `--cpu-moe` / `--n-cpu-moe` / `--n-cpu-ffn` shortcuts. `override_tensor` can express them.
- Fitting with an MTP sidecar model, or fitting together with an explicit device placement.
- Changing defaults such as `speculative.n_max` (3) or `flash_attention`.
- RPC devices (`add-llama-cpp-rpc-mesh-placement`). Buffer type names from RPC devices work with `override_tensor` once that change lands, without further work here.

## Capabilities

### New Capabilities
- `llama-cpp-model-loading`: how the llama-cpp provider loads a model's weights. Covers load and lazy modes, tensor buffer-type overrides, extra GGUF shards, the MoE expert cache, their validation, and their part in a loaded model's identity.

### Modified Capabilities
- `model-context-window`: "llama.cpp fits the model by default". Bundled-MTP speculative decoding no longer skips the fit, and the fit keeps configured tensor overrides.
- `hf-gguf-model-resolution`: "Split models are fetched whole". When `shards` is configured, only the first part of a split `model` is fetched and loaded together with the shards.

## Impact

- `qmt-llama-cpp` (`crates/providers/llama-cpp`), features `native` / `common`:
  - `config.rs`: new fields and JSON Schema.
  - `provider.rs`: path resolution, cache key, fit, `load_from_splits`.
  - `context.rs`: MoE cache.
  - `config` parse tests.
- `querymt-provider-common`: shard ref parsing accepts any file extension in explicit HF file refs, and split-part expansion can be limited to the first part.
- External `llama-cpp-2` / `llama-cpp-sys-2` (`querymt/llama-cpp-rs`, branch `feat/bump_llamacpp`, pinned at `da7edcb`):
  - new safe APIs;
  - `wrapper_common.cpp` `llama_rs_fit_params` takes a path list and an extra model.
  - The provider's git pin moves to the patched commit.
- Public config (TOML/JSON): new optional `llama_cpp` keys. Additive, not breaking.
- Behaviour: models with bundled `speculative` now fit to device memory by default. That changes their chosen `n_ctx` and offload, and reports a context window where none was reported before. `fit = false` restores the old behaviour.
- Docs: `docs/docs/core/available-providers.md` (llama.cpp section).
