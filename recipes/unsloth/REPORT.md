# Unsloth recipes report

Generated from the Unsloth model guides (https://unsloth.ai/docs/models) by
`scripts/recipes/unsloth.py` (see `recipes/NOTICE`). The model files come from the
Hugging Face repositories below, pinned to the named commit.

- Recipes: 27
- Models: 7

## Recipes

| Recipe | Quant | Download | Needs |
|--------|-------|---------:|-------|
| `deepseek-v4-flash-0731-ud-iq1-s` | `UD-IQ1_S` | 82.5 GB | VRAM 24 GB, RAM 96 GB |
| `deepseek-v4-flash-0731-ud-iq2-xxs` | `UD-IQ2_XXS` | 90.9 GB | VRAM 24 GB, RAM 96 GB |
| `deepseek-v4-flash-0731-ud-iq3-xxs` | `UD-IQ3_XXS` | 104.2 GB | VRAM 24 GB, RAM 128 GB |
| `deepseek-v4-flash-0731-ud-q4-k-xl` | `UD-Q4_K_XL` | 155.1 GB | VRAM 24 GB, RAM 192 GB |
| `glm-5.3-flash-ud-iq1-s` | `UD-IQ1_S` | 94.2 GB | VRAM 24 GB, RAM 96 GB |
| `glm-5.3-flash-ud-iq2-xxs` | `UD-IQ2_XXS` | 103.0 GB | VRAM 24 GB, RAM 128 GB |
| `glm-5.3-flash-ud-iq3-xxs` | `UD-IQ3_XXS` | 121.5 GB | VRAM 24 GB, RAM 128 GB |
| `glm-5.3-flash-ud-iq4-xs` | `UD-IQ4_XS` | 158.0 GB | VRAM 24 GB, RAM 192 GB |
| `inkling-2-mini-ud-q2-k-xl` | `UD-Q2_K_XL` | 9.8 GB | VRAM 12 GB |
| `inkling-2-mini-ud-q3-k-xl` | `UD-Q3_K_XL` | 14.3 GB | VRAM 16 GB |
| `inkling-2-mini-ud-q4-k-xl` | `UD-Q4_K_XL` | 18.3 GB | VRAM 24 GB |
| `inkling-2-mini-ud-q8-k-xl` | `UD-Q8_K_XL` | 23.5 GB | VRAM 32 GB |
| `muse-glimmer-30b-ud-q4-k-xl` | `UD-Q4_K_XL` | 17.9 GB | VRAM 24 GB |
| `qwen38-27b-ud-iq3-xxs` | `UD-IQ3_XXS` | 11.9 GB | VRAM 12 GB |
| `qwen38-27b-ud-iq4-xs` | `UD-IQ4_XS` | 15.3 GB | VRAM 16 GB |
| `qwen38-27b-ud-q4-k-xl` | `UD-Q4_K_XL` | 18.6 GB | VRAM 24 GB |
| `qwen38-27b-ud-q6-k-xl` | `UD-Q6_K_XL` | 26.2 GB | VRAM 32 GB |
| `qwen38-27b-ud-q8-k-xl` | `UD-Q8_K_XL` | 32.4 GB | VRAM 48 GB |
| `qwen38-flash-next-ud-iq1-s` | `UD-IQ1_S` | 67.3 GB | RAM 48 GB |
| `qwen38-flash-next-ud-q2-k-xl` | `UD-Q2_K_XL` | 80.5 GB | RAM 64 GB |
| `qwen38-flash-next-ud-iq3-xxs` | `UD-IQ3_XXS` | 84.5 GB | RAM 64 GB |
| `qwen38-flash-next-ud-iq4-xs` | `UD-IQ4_XS` | 94.6 GB | RAM 80 GB |
| `qwen38-flash-next-ud-q4-k-xl` | `UD-Q4_K_XL` | 112.2 GB | RAM 96 GB |
| `qwen4-35b-a3b-ud-iq2-xxs` | `UD-IQ2_XXS` | 24.3 GB | VRAM 12 GB |
| `qwen4-35b-a3b-ud-q3-k-xl` | `UD-Q3_K_XL` | 31.8 GB | VRAM 16 GB |
| `qwen4-35b-a3b-ud-iq4-xs` | `UD-IQ4_XS` | 32.9 GB | VRAM 24 GB |
| `qwen4-35b-a3b-ud-q4-k-xl` | `UD-Q4_K_XL` | 37.1 GB | VRAM 32 GB |

## Models

| Model | Guide | Repository | Commit |
|-------|-------|------------|--------|
| DeepSeek-V4-Flash-0731 | https://unsloth.ai/docs/models/deepseek-v4 | `unsloth/DeepSeek-V4-Flash-0731-GGUF` | `fbbb5b93fb787c21338159b0af3318bb3f4d9768` |
| GLM-5.3-Flash | https://unsloth.ai/docs/models/glm-5.3-flash | `unsloth/GLM-5.3-Flash-GGUF` | `a38483c8cd5df544f53d70fb281afe97369d5ab6` |
| Inkling 2 Mini | https://unsloth.ai/docs/models/inkling-2-mini | `unsloth/Inkling-2-Mini-GGUF` | `8078d149286eec7193795413b9e0643da6d11fa1` |
| Muse Glimmer 30B | https://unsloth.ai/docs/models/muse-glimmer | `unsloth/Muse-Glimmer-30B-GGUF` | `faa5b025c584459c13febfa5c59883516710ae39` |
| Qwen3.8 27B | https://unsloth.ai/docs/models/qwen3.8 | `unsloth/Qwen3.8-27B-GGUF` | `4af51b3542f775b0a8e4b310bfb3f17e01c306c9` |
| Qwen3.8 Flash Next | https://unsloth.ai/docs/models/qwen3.8-next | `unsloth/Qwen3.8-Flash-Next-GGUF` | `f5d175de2cf7f720d45d6064019a81fcf056e986` |
| Qwen4 35B A3B | https://unsloth.ai/docs/models/qwen4 | `unsloth/Qwen4-35B-A3B-GGUF` | `3260a77d6f04ad2a5b227b1915b6a1d148140fad` |

## MoE cache fit

Whether the recipes of a model set `moe_cache_fit = true`, which lets the provider pick
the MoE cache arguments (experts in RAM, cache size, ubatch) from free device memory.

| Model | `moe_cache_fit` | Why |
|-------|-----------------|-----|
| DeepSeek-V4-Flash-0731 | true | Far larger than one 24 GB GPU with n_ctx fixed and no tensor override: the fit moves the experts to RAM and sizes the MoE cache. The ctx-384k variant is fitted with its own context size. |
| GLM-5.3-Flash | true | 103 to 190 GB on one 24 GB GPU with n_ctx fixed and no tensor override: the fit moves the experts to RAM and gives the rest of the GPU to the MoE cache. |
| Inkling 2 Mini | not set | The tiers fit their GPU and n_ctx is left to the layer fit. With n_ctx unset the MoE cache fit measures the trained context and would move every expert to RAM where today the context is shortened. |
| Muse Glimmer 30B | not set | A dense model: it has no experts for the fit to place. |
| Qwen3.8 27B | not set | A dense model: it has no experts to place in RAM or to cache. |
| Qwen3.8 Flash Next | true | The experts are already in RAM by an override, so the fit keeps the placement and sizes the MoE cache and the ubatch; load_mode = mmap is kept. Without a GPU it changes nothing. |
| Qwen4 35B A3B | not set | The n-gram (engram) table override counts as a placement given and no expert is in RAM, so the fit could never choose anything; it would only cost load time. |

## Waiting

Parts of the guides left out until QueryMT supports them.

| Model | Left out | Reason |
|-------|----------|--------|
| DeepSeek-V4-Flash-0731 | DSpark drafter (dspark-DeepSeek-V4-Flash-0731-Q8_0.gguf) | needs the DSpark speculative type in the llama_cpp provider (Phase 5); it also needs about 10 GB more memory. |
| DeepSeek-V4-Flash-0731 | DeepSeek-V4.1-Flash-1017 | not generated; its smallest quant is 233 GB, beyond the 192 GB tier. |
| GLM-5.3-Flash | MTP (n=2) | Unsloth documents it for its own llama.cpp branch; it is not verified on the llama.cpp QueryMT bundles (Phase 5). |
| GLM-5.3-Flash | UD-Q3_K_XL (148 GB) and larger quants | not generated; they need more than the 192 GB RAM tier (UD-Q4_K_XL is 200 GB). |
| Inkling 2 Mini | DSpark drafter (dspark-Inkling-2-Mini-Q8_0.gguf) | needs the DSpark speculative type in the llama_cpp provider (Phase 5). |
| Muse Glimmer 30B | DFlash drafter (dflash-kquant.gguf) | needs the DFlash speculative type in the llama_cpp provider; llama.cpp has it (`--spec-type draft-dflash`), but the llama-cpp-rs bindings QueryMT uses only create MTP drafts. |
| Qwen3.8 Flash Next | MTP head (MTP/mtp-Qwen3.8-Flash-Next-shared-Q8_0.gguf) | Unsloth documents it only for its own llama.cpp branch (qwen4exp/mtp) with a sidecar file (Phase 5). |
| Qwen4 35B A3B | DFlash drafter (MTP/dflash-Qwen4-35B-A3B-*.gguf) | needs the DFlash speculative type in the llama_cpp provider (Phase 5). |
