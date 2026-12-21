# Proposal

## Why

The `llama_cpp` provider exposes one kind of speculative decoding, MTP (`speculative.type = "mtp"`). llama.cpp also ships DFlash block-diffusion drafters (`--spec-type draft-dflash`, `draft-dflash2`). They use a small separate draft GGUF trained against a target model and propose a whole block of tokens per step. For targets without MTP heads they are the only model-based drafter llama.cpp offers, and DFlash2 drafts are published for current Qwen and DeepSeek models. The provider can't use them today:
- `SpeculativeType` has one variant;
- the drafter wrapper in `llama-cpp-2` hard-codes MTP.

The `llama-cpp-rs` change `add-speculative-draft-types` lifts the second limit. This change exposes it in the provider, together with two speculative features the same wrapper unlocks:
- probabilistic drafting with rejection verification, which raises acceptance when the temperature is above zero;
- speculative decoding for requests with images or audio, which today silently fall back to plain decoding.

## What Changes

- `speculative.type` accepts `dflash` (alias `draft-dflash`) and `dflash2` (alias `draft-dflash2`):
  - `dflash` runs any DFlash-family draft with the driver its head selects, as llama.cpp's `draft-dflash` does;
  - `dflash2` requires a DFlash2 head.
- With a DFlash type, `speculative.model` is required. A config without it fails with an error naming the key.
- A request with a DFlash type fails with an error naming the expected and the found draft type when:
  - the draft GGUF is not a DFlash draft of the requested type;
  - its vocabulary is not compatible with the target.
- `speculative.n_max` defaults to the draft's trained block size minus one for DFlash types (llama.cpp's own limit), and stays 3 for MTP. A larger configured value is clamped to that limit, with a log line.
- New key `speculative.probabilistic` (boolean, default `false`):
  - drafters that can sample (MTP, DFlash2) sample their drafts at the request's temperature;
  - the provider verifies by rejection sampling instead of sample-and-match;
  - at temperature 0, and for requests constrained by a tool grammar or `json_schema`, verification stays sample-and-match.
- **BREAKING (provider behavior)**: a request with images or audio on a provider with `speculative` configured now uses speculative decoding. It used to log "MTP is disabled for multimodal requests" and decode without a drafter. As before, the request runs in a context of its own, without prompt-cache reuse.
- **BREAKING (public Rust API)**:
  - `SpeculativeType` gains `Dflash` and `Dflash2`, so exhaustive matches break;
  - `SpeculativeConfig` gains the public field `probabilistic`, so struct literals without `..` break.
- `llama-cpp-2` moves to the branch carrying `add-speculative-draft-types`, and the provider migrates to the renamed `Speculative*` API.
- Logs and the debug summary name the speculative type instead of "MTP" (`speculative (dflash2) complete: …`).
- Docs: `docs/docs/core/available-providers.md` (option table, "Speculative decoding" notes, sidecar placement and fit notes), `CHANGELOG.md` under "Unreleased".

## Non-goals

- `draft-dspark` and `draft-lilicorr` as their own `speculative.type` values. A DSpark or LiliCorr draft runs under `dflash`, which picks the driver from the draft's head.
- `speculative.type = "auto"` (inferring the type from the draft GGUF).
- Fitting DFlash drafts to device memory, or running the MoE cache fit with them. A `speculative.model` sidecar keeps skipping both, as today.
- Discovering a DFlash sidecar in the target's Hugging Face repository (llama.cpp's `--dflash` download).
- Prompt-cache reuse for speculative requests with media.
- Exposing llama.cpp's draft backend-sampling switch, and the n-gram speculative types.
- New recipe keys. A recipe can already set `speculative.type = "dflash2"` with the draft in `[model] draft`. `speculative.probabilistic` stays unavailable to recipes until a recipe needs it.
- Recipes that use DFlash drafts.

## Capabilities

### New Capabilities

- `llama-cpp-speculative-decoding`: how the `llama_cpp` provider decodes speculatively:
  - the speculative types and their draft-model requirements;
  - the draft length and its default per type;
  - probabilistic drafting and its verification;
  - speculative decoding of requests with media.

### Modified Capabilities

- `llama-cpp-model-loading`: "llama.cpp speculative type spelling" also accepts `draft-dflash` and `draft-dflash2`.
- `llama-cpp-context-reuse`: "Speculative decoding reuses with its draft state" covers every speculative type, and changing the type releases the kept context.
- `hf-gguf-model-resolution`: new requirement: a DFlash draft reference resolves and is fetched like an MTP sidecar, and leaving it unset is an error rather than a bundled-MTP fallback. The existing "Model reference forms" requirement is unchanged; its "unset uses bundled MTP tensors" still holds for `mtp`.

## Impact

- **Cargo packages**:
  - `qmt-llama-cpp` (feature `common`, and through it `native`, `metal`, `cuda`, `rocm`, `vulkan`):
    - `Cargo.toml` (pin);
    - `src/config.rs`, `src/mtp.rs` (renamed to `src/speculative.rs`), `src/pair.rs`, `src/context.rs`, `src/provider.rs`;
    - `src/generation.rs`, `src/tools/generation.rs`, `src/tools/sampler.rs`;
    - `src/live_tests.rs`.
  - Downstream (checked, not changed): `querymt-recipes` (dev-dependency of `qmt-llama-cpp`; its `speculative` key list is unchanged).
- **TOML/JSON config**:
  - new values `dflash`, `draft-dflash`, `dflash2` and `draft-dflash2` for `speculative.type`;
  - new key `speculative.probabilistic`;
  - `speculative.model` becomes required for DFlash types;
  - the default of `speculative.n_max` depends on the type.

  The provider's JSON schema changes accordingly.
- **Provider behavior (BREAKING)**: speculative decoding for requests with media.
- **Public Rust API (BREAKING)**: `SpeculativeType` variants and the `SpeculativeConfig` field, as above.
- **Dependencies**: `llama-cpp-2` branch change; vendored llama.cpp `b13568` (from the prerequisite bump). No new crate. Not built for `wasm32-wasip1` (native provider).
- **Not affected**: ACP payloads, typeshare types, the Extism plugin contract, the session DB, Python bindings, `querymt-gpui`, provider wire shapes.
- **Prerequisite**: `llama-cpp-rs` changes `update-llama-cpp-b13568` (bump) and `add-speculative-draft-types`, released on a `querymt/llama-cpp-rs` branch.
