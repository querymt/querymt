# Design

## Context

See proposal.md for the motivation. All code is in the `qmt-llama-cpp` package (`crates/providers/llama-cpp`), under `cfg(feature = "common")` like the rest of the speculative path.

- **Config:** `src/config.rs` `SpeculativeType` (one variant, `Mtp`, alias `draft-mtp`) and `SpeculativeConfig` (`model`, `n_max`, `n_min`, `p_min`, `n_gpu_layers`, `main_gpu`).
  - `SpeculativeConfig::uses_bundled_mtp` is `model.is_none()`.
  - `SpeculativeConfig::params` builds `llama_cpp_2::speculative::MtpSpeculativeParams` with the default `n_max` 3.
- **Generation:** `src/mtp.rs` `run_mtp` owns the generation loop: prepare the pair (kept slot or own), `begin`, then per round `draft`, verify with `ConstrainedSampler::sample` (sample-and-match), `accept`, and `clear_from` on both contexts.
  - `validate_models` checks NextN layers, the `n_embd_nextn` width and the vocabulary size.
  - The pair is created with `LinkedContexts::new` and `MtpSpeculative::from_linked`.
- **Context parameters:** `src/context.rs`:
  - `ContextSettings::mtp_draft_params` (`with_context_type(LlamaContextType::Mtp)`);
  - `ContextSettings::mtp_target_params`, whose `mtp_target_params` raises `n_batch` to `n_max + 1` and sets `n_rs_seq = n_max`.
- **Pair:** `src/pair.rs` `SpecPair` wraps `MtpSpeculative`; `process_prompt` decodes the whole prompt span on the target, then calls `process`.
- **Kept-context key:** `src/slot.rs` `ContextKey::speculative: Option<SpecKey>`, built from every `SpeculativeConfig` field.
- **Loading:** `src/provider.rs`:
  - `sidecar_model_params` loads every sidecar with `with_load_mtp(true)`;
  - `bundled_mtp_requested` / `sidecar_configured` decide the target's MTP layers and the fit skip (`SIDECAR_SKIP_REASON`);
  - `ModelCacheKey` carries `mtp_model_path` and `mtp_n_gpu_layers`.
- **Callers:** `src/generation.rs` `generate` / streaming and `src/tools/generation.rs` call `run_mtp` only when `bitmaps.is_empty()`. Media requests log "MTP is disabled for multimodal requests" and take the plain path, which releases the slot and runs `MtmdInputChunks::eval_chunks` on a context of their own.
- **Sampling:** `src/tools/sampler.rs` `build_standard_sampler` chains penalties, top-k, top-p, min-p, then `temp` + `dist(seed)` or `greedy`. `ConstrainedSampler` adds the GBNF or llguidance check by rejection.
- **Upstream:**
  - `draft-dflash` picks the driver from the draft's head;
  - DFlash drafts are separate GGUFs loaded without MTP layers (`common_model_params_to_llama` sets `load_mtp` only for `draft-mtp`);
  - the MTP and DFlash drivers read `prompt` only for a size warning in `begin`, and not at all in `draft`.

## Goals / Non-Goals

**Goals:**
- One speculative run function for every type. DFlash adds only model validation, context types, `n_max` sizing and sidecar load flags.
- Rejection verification that preserves the target distribution of the request's sampler chain, without touching constrained (grammar) sampling.
- Media requests use the same loop, entering it through `Speculative::eval_chunk` instead of `process_prompt`.

**Non-Goals:**
- Prompt-cache reuse for media requests. Their pair is created per request, as the plain media path does.
- Changes to the fit or placement code beyond the sidecar `load_mtp` flag.

## Decisions

### D1. Config surface
- `SpeculativeType` gains `Dflash` (`#[serde(alias = "draft-dflash")]`) and `Dflash2` (`#[serde(alias = "draft-dflash2")]`). It is not made `#[non_exhaustive]`; per AGENTS.md no compatibility layer is added, and the BREAKING note in the proposal covers it.
- `SpeculativeConfig` gains `probabilistic: Option<bool>`.
- `LlamaCppConfig::validate` (the existing `speculative.params()` call site, `config.rs` around `speculative.params().map_err(invalid)`) also rejects a DFlash type without `model`, with the message `speculative.model is required for speculative.type = "dflash2": DFlash drafts are separate GGUF files`.
- `SpeculativeConfig::params` becomes `params(&self, block_size: Option<u32>) -> Result<SpeculativeParams, String>`:
  - `n_max` defaults to 3 for `Mtp` and to `block_size - 1` for DFlash;
  - a larger DFlash value is clamped, and the clamp is returned so that the caller can log it once;
  - config-time validation calls it with `None` and skips the DFlash default.
- `SpecKey` adds `probabilistic`.

*Alternative:* `n_max` as a required key for DFlash. Rejected: the right value depends on the draft file, which users should not have to look up.

### D2. Kind-aware model validation and loading
- `validate_models(kind, target, draft)` dispatches:
  - **MTP:** the existing checks.
  - **DFlash:**
    - `draft.dflash_variant()` is not `None` (`dflash`), or is `Dflash2` (`dflash2`), otherwise `InvalidRequest("speculative.type = \"{kind}\" needs a {kind} draft model, found draft type {variant}")`;
    - then `llama_cpp_2::speculative::are_compatible(target, draft)`.

  `Speculative::from_linked` repeats the variant check; the provider check exists to give a request-level error before any context is created.
- `sidecar_model_params` takes the kind and calls `with_load_mtp(true)` only for `Mtp`, mirroring upstream's `common_model_params_to_llama`. The target already loads without MTP layers for DFlash, because `uses_bundled_mtp()` is false when `model` is set.
- `ModelCacheKey` gains the kind, so an MTP sidecar load and a DFlash load of the same path are not shared (their `load_mtp` differs).

### D3. Context parameters per kind
- `mtp_draft_params` becomes `draft_params(kind, …, n_max)`: `LlamaContextType::Mtp` for MTP, `Default` for DFlash. Everything else is unchanged (no `n_rs_seq`, no `swa_full`, no MoE cache, the configured threads), except the output limits of a DFlash draft context.
- **Draft output limits (found by the live test on a real draft):** DFlash decodes its whole noise block (the anchor and `n_max` masks) in one pass, with an output at every position, and samples them on the backend (`SpeculativeParams::backend_sampling` defaults to on). llama.cpp's default of one output per sequence refuses that decode (`backend sampling supports at most 1 outputs per sequence`), `draft` then returns nothing, and every round degrades to a plain step with no error. So for DFlash `draft_params` sets `n_outputs_max` and `n_outputs_max_per_seq` to `n_max + 1`, as llama.cpp's `common_speculative_context_params` does for the block drafters. MTP keeps the defaults. DFlash2 does not sample on the backend, so it ran without this, but gets the same limits.
- The target needs `n_batch >= n_max + 1` and `n_rs_seq = n_max` **before** the pair is created. So `run_speculative` computes the effective `n_max` first: `models.draft.dflash_block_size()` feeds `SpeculativeConfig::params`.
- After `Speculative::from_linked`, `debug_assert!(spec.n_max() == params.n_max)` guards against upstream clamping differently. In release builds a mismatch logs a warning; generation is still correct, because `draft` never returns more than `spec.n_max()`.

The fit's `mtp_target_params` caller (`provider.rs` `bundled_mtp_n_max`) is used only for bundled MTP and does not change.

### D4. One run function: `mtp.rs` becomes `speculative.rs`
- `run_mtp` / `MtpRequest` / `MtpRunStats` become `run_speculative` / `SpeculativeRequest` / `SpeculativeRunStats`. The stats gain `kind` and `verify: Verify { Match, Rejection }` for the debug summary.
- The loop body is unchanged for sample-and-match: same `clear_from(draft, pending_position)` before verification and `clear_from(target|draft, committed_end)` after.
  - This is valid for DFlash: its `draft` writes the placeholder block at `pos0..pos0+n_max` in the draft's KV cache, and `process` re-injects target features at target positions.
  - `SpecPair::process_prompt` keeps decoding a whole span and then calling `process` once. Each `llama_decode` call exposes the target features of that whole batch, which is what DFlash reads.

```mermaid
flowchart TD
    A[request] --> B{media?}
    B -- no --> C[prepare kept or own pair<br/>process_prompt]
    B -- yes --> D[release slot, own pair<br/>eval_chunk per chunk]
    C --> E[begin]
    D --> E
    E --> F[draft or draft_with_candidates]
    F --> G{rejection?}
    G -- no --> H[sample-and-match]
    G -- yes --> I[verify_rejection over p from dist chain]
    H --> J[accept, clear_from, emit]
    I --> J
    J --> F
```

### D5. When verification uses rejection
Rejection is used only when all of these hold:
- `speculative.probabilistic == Some(true)`;
- the request's temperature is above 0;
- the sampler is unconstrained (`!sampler.uses_llguidance()` and no GBNF grammar, that is `SpeculativeRequest::sampler` is `None`, as for plain chat and completion).

Everything else stays sample-and-match. Rejection under a grammar would need the grammar-masked `p` over the whole candidate set at every position. That is the full-vocabulary mask that `ConstrainedSampler` avoids by design (docs: "the whole vocabulary is masked only when that token is rejected").

*Alternative:* masking only the chain's top candidates. Rejected: with `top_k` unset, the candidate set is the whole vocabulary.

### D6. The target distribution `p`
- `tools/sampler.rs` splits `build_standard_sampler` into `standard_chain(params)` (penalties, top-k, top-p, min-p, temperature) and the terminal `dist`/`greedy`.
- A new `DistributionSampler` holds a second instance of the chain without the terminal. Its `p(ctx, idx)` takes `ctx.token_data_array_ith(idx)`, applies the chain, and softmaxes the remaining candidates into probabilities.
- The run accepts every emitted token on both the sampling chain and the distribution chain, so penalty history stays the same.
- `llama_cpp_2::speculative::verify_rejection(draft, |i| dist.p(ctx, i), seed)` returns `accepted` and `next`.
  - The seed is `SamplingParams::seed` mixed with the round number. This keeps a request reproducible for a fixed seed and gives each round fresh randomness.
  - Drafter randomness: `draft_with_candidates(…, temperature, seed)` with the same seed.

### D7. Media requests
- In `generation.rs` (complete and streaming) and `tools/generation.rs`, the `cfg.speculative.is_some() && bitmaps.is_empty()` branch drops the `bitmaps.is_empty()` condition, and the "MTP is disabled for multimodal requests" warning goes.
- `SpeculativeRequest` gains `media: MediaInputs` (the multimodal context and the bitmaps; empty means no media), and `run_speculative` tokenizes the prompt itself. With media, `run_speculative`:
  1. releases the slot (as the plain media path does);
  2. creates its own pair, sized from the chunks' total tokens (`MtmdInputChunks::total_tokens`, the cells the prompt fills; `total_positions` is smaller for M-RoPE images) plus `max_tokens`, with `n_ubatch = n_batch` (as `request_context` does for media);
  3. runs `check_media_chunks`;
  4. calls `spec.eval_chunk` for each chunk, with `logits_last` on the last chunk;
  5. calls `begin` with the chunks' text tokens, which MTP and DFlash use only for a size warning.

  `pending_position` starts at the returned position; `kept.tokens` is not maintained, because the pair is not kept.
- The `prompt` argument of `draft` gets the text tokens plus accepted tokens. The MTP and DFlash drivers ignore it.

### D8. Logging
Log lines and errors say "speculative ({kind})" instead of "MTP". `SpeculativeRunStats` gains `kind`, `driver` (from `draft.dflash_variant()` for DFlash) and `verify`, and the `log::debug!` summary prints them. The crate has no log-capture helper, so scenarios that name the debug summary are tested by calling `run_speculative` in-crate (as `live_tests.rs` reaches crate internals) and asserting on the returned `SpeculativeRunStats`, the values the summary prints.

Live tests follow `src/live_tests.rs`: `#[ignore]`, `gate()` on `QMT_RUN_LIVE_LLAMA_REUSE=1`, and new model variables:
- `QMT_LLAMA_DFLASH_TARGET`, `QMT_LLAMA_DFLASH_MODEL` and `QMT_LLAMA_DFLASH2_MODEL`;
- `QMT_LLAMA_VISION_MTP_MODEL` and `QMT_LLAMA_VISION_MTP_MMPROJ`.

## Risks / Trade-offs

- **[DFlash checkpoints]** Plain DFlash and DFlash2 keep no speculative state (upstream `get_state` returns false), so a checkpoint is the two contexts' states. DSpark and LiliCorr keep context features. → The `Draft state cannot be restored` path already reprocesses the whole prompt. The DFlash live test covers DFlash2 reuse; DSpark and LiliCorr reuse is untested and noted in the docs.
- **[Memory with a DFlash sidecar]** No fit runs, as for any sidecar. The target also allocates a feature buffer for DFlash (layer inputs of the tapped layers). → Documented in the docs' fit note: set `n_ctx`, and leave headroom.
- **[Media pair size]** The media pair is created per request, which costs a context allocation per image request, the same as the plain media path today.
- **[Rejection quality depends on `p` matching the sampling chain]** → Both come from `standard_chain`, so the parameters cannot drift. A unit test compares the argmax of `p` with the greedy chain at temperature 0.
- **[Breaking public API]** `SpeculativeType` / `SpeculativeConfig` → CHANGELOG entry. In-tree users (`querymt-recipes` tests only build TOML) are unaffected.

## Migration Plan

1. Land the `llama-cpp-rs` prerequisites and publish the branch. Pin it in `crates/providers/llama-cpp/Cargo.toml`.
2. Rename to the new `Speculative*` API (mechanical), then implement D1–D8.
3. Configs keep working: `type = "mtp"` behaves as before, except that media requests now use speculative decoding.

Rollback: revert, and pin the previous branch. Saved configuration rolls back with it: before running the reverted provider, remove `speculative.probabilistic` (even `false`) and change `speculative.type = "dflash"` / `"dflash2"` to `mtp` (or remove `speculative`) in provider configs and saved recipes, or select a compatible recipe. The old provider rejects these keys and values.
