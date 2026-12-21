# Tasks

Conventions for every group:

- Provider tests run with `cargo nextest run -p qmt-llama-cpp --no-default-features --features native --lib --tests -E 'test(/<name>/)'`. Below this is written as `nextest(<name>)`.
- A scenario is written as `<capability> / <Scenario name>`. Its test has the scenario's name in snake_case.
- Tests marked *live* are `#[ignore]`, gated by `QMT_RUN_LIVE_LLAMA_REUSE=1` (`src/live_tests.rs` `gate()`), and take their models from the variables in design D8. They run with `--run-ignored only` when the variables are set and print "skipped" otherwise.

## 0. Preconditions

- [x] 0.1 Confirm the `llama-cpp-rs` changes `update-llama-cpp-b13568` and `add-speculative-draft-types` are merged on a `querymt/llama-cpp-rs` branch. Record the branch name here.
  - Branch: `chore/b13568` (origin head `b4c3c40`, vendored llama.cpp `b13568`); it exports `Speculative`, `SpeculativeParams`, `SpeculativeKind`, `SpeculativeError`, `draft_with_candidates`, `verify_rejection`, `are_compatible`, `eval_chunk`, `LlamaModel::dflash_block_size`.
- [x] 0.2 Check `cargo nextest --version`. If it is missing, tell the user and record the `cargo test` fallback here.
  - `cargo-nextest 0.9.136` is installed; no fallback needed.

## 1. Pin and API migration

- [x] 1.1 In `crates/providers/llama-cpp/Cargo.toml`, point `llama-cpp-2` at the branch from 0.1 and run `cargo update -p llama-cpp-2`. Verify: `Cargo.lock` names that branch.
  - `cargo update -p llama-cpp-2`: `Cargo.lock` now has `llama-cpp-2` and `llama-cpp-sys-2` at `branch=chore/b13568#b4c3c404`; no `b13465` entries remain.
- [ ] 1.2 Rename the module `src/mtp.rs` to `src/speculative.rs`, and `run_mtp` / `MtpRequest` / `MtpRunStats` to `run_speculative` / `SpeculativeRequest` / `SpeculativeRunStats`. Move `src/pair.rs` and `src/slot.rs` to the `llama_cpp_2::speculative::{Speculative, SpeculativeParams, SpeculativeKind, SpeculativeError}` API, with no behavior change. Verify: `cargo check -p qmt-llama-cpp --no-default-features --features native --tests` passes, and the existing `nextest(speculative_request_continues_a_conversation|rejected_drafts_are_not_kept|draft_state_cannot_be_restored|switching_speculative_decoding_on_or_off)` pass (llama-cpp-context-reuse / Speculative request continues a conversation, / Rejected drafts are not kept, / Draft state cannot be restored, / Switching speculative decoding on or off).

## 2. Configuration

- [ ] 2.1 Add `SpeculativeType::Dflash` (alias `draft-dflash`) and `Dflash2` (alias `draft-dflash2`) in `src/config.rs` (design D1). Add parse tests:
  - `dflash_type_accepted` (llama-cpp-speculative-decoding / dflash type accepted);
  - `dflash2_type_accepted` (llama-cpp-speculative-decoding / dflash2 type accepted);
  - `unknown_speculative_type_rejected` (llama-cpp-speculative-decoding / Unknown speculative type rejected);
  - `draft_dflash2_spelling_selects_dflash2` (llama-cpp-model-loading / draft-dflash2 spelling selects DFlash2).

  Keep `draft_mtp_spelling_selects_mtp` (llama-cpp-model-loading / draft-mtp spelling selects MTP). Verify: `nextest(dflash_type_accepted|dflash2_type_accepted|unknown_speculative_type_rejected|draft_dflash2_spelling_selects_dflash2|draft_mtp_spelling_selects_mtp)`.
- [ ] 2.2 Reject a DFlash type without `speculative.model` in the config validation that already calls `speculative.params()` (design D1). Test `dflash_without_a_draft_model_rejected`: assert the error names `speculative.model`, and that `provider::resolve_lora_paths` / the fetch closure is never called (llama-cpp-speculative-decoding / DFlash without a draft model rejected). Verify: `nextest(dflash_without_a_draft_model_rejected)`.
- [ ] 2.3 Add `SpeculativeConfig::probabilistic: Option<bool>`, and add it to `SpecKey` in `src/slot.rs`. Tests:
  - `probabilistic_drafting_off_by_default`: unset reads as `false`, and the run's verify mode is `Match` (asserted on the verify-mode helper of design D5) (llama-cpp-speculative-decoding / Probabilistic drafting off by default);
  - `non_boolean_probabilistic_rejected`, in TOML and JSON (llama-cpp-speculative-decoding / Non-boolean probabilistic rejected);
  - an accepted-value test, `probabilistic_true_is_read`.

  Verify: `nextest(probabilistic_drafting_off_by_default|non_boolean_probabilistic_rejected|probabilistic_true_is_read)`.
- [ ] 2.4 Make `SpeculativeConfig::params` take the draft block size and return the clamp (design D1). Unit tests:
  - `dflash_draft_length_defaults_to_the_block`: block 16, no `n_max`, gives 15 (llama-cpp-speculative-decoding / DFlash draft length defaults to the block);
  - `large_dflash_draft_length_clamped`: `n_max = 64`, block 16, gives 15, with the clamp reported (llama-cpp-speculative-decoding / Large DFlash draft length clamped);
  - `mtp_draft_length_default_kept` (llama-cpp-speculative-decoding / MTP draft length default kept).

  Keep `speculative_params_validate_bounds`. Verify: `nextest(dflash_draft_length_defaults_to_the_block|large_dflash_draft_length_clamped|mtp_draft_length_default_kept|speculative_params_validate_bounds)`.
- [ ] 2.5 Group check: `cargo check -p qmt-llama-cpp --no-default-features --features native --tests`, then `nextest(speculative|dflash|probabilistic)`, then `cargo fmt -p qmt-llama-cpp -- --check`, then `cargo clippy -p qmt-llama-cpp --no-default-features --features native --all-targets -- -D warnings`.

## 3. Loading, validation and contexts

- [ ] 3.1 In `src/provider.rs`:
  - `sidecar_model_params` takes the kind and sets `with_load_mtp(true)` only for MTP;
  - `ModelCacheKey` gains the kind (design D2).

  Tests:
  - `dflash_target_loads_without_mtp_tensors`: target params for a DFlash config have `load_mtp` off, the sidecar params too, and an MTP sidecar keeps it on (llama-cpp-speculative-decoding / DFlash target loads without MTP tensors);
  - `dflash_sidecar_skips_the_fit`: `fit_settings` is `None` and the warning names the sidecar, like `sidecar_mtp_model_skips_the_fit` (llama-cpp-speculative-decoding / DFlash sidecar skips the fit).

  Keep `sidecar_key_carries_its_path_and_gpu_layers` and extend it with the kind. Verify: `nextest(dflash_target_loads_without_mtp_tensors|dflash_sidecar_skips_the_fit|sidecar_)`.
- [ ] 3.2 Add the DFlash draft reference test `dflash_draft_reference_fetched_like_the_model` next to `sidecar_tag_resolves_like_the_model_tag`. Using the fake fetch closure, assert that the explicit `hf:` file is fetched at the configured `revision` and that no tag resolution runs (hf-gguf-model-resolution / DFlash draft reference fetched like the model). Verify: `nextest(dflash_draft_reference_fetched_like_the_model|sidecar_tag_resolves_like_the_model_tag)`.
- [ ] 3.3 Implement kind-aware `validate_models` (design D2) and `ContextSettings::draft_params(kind, …)` (design D3). Compute the effective `n_max` from `dflash_block_size()` before the target params, and log the clamp once.
  - Unit test the validation dispatch with a small pure helper over `(kind, DflashVariant, compatible)`.
  - *Live* tests on `QMT_LLAMA_DFLASH_TARGET` with:
    - a non-DFlash draft (`QMT_LLAMA_REUSE_MODEL`): `non_dflash_draft_rejected` (llama-cpp-speculative-decoding / Non-DFlash draft rejected);
    - `QMT_LLAMA_DFLASH_MODEL` under `dflash2`: `dflash_draft_for_dflash2_rejected` (llama-cpp-speculative-decoding / DFlash draft for dflash2 rejected);
    - `QMT_LLAMA_DFLASH2_MODEL` under `dflash`: `dflash_runs_a_dflash2_draft`, asserting `stats.driver == Dflash2` and `rounds >= 1` (llama-cpp-speculative-decoding / dflash runs a DFlash2 draft).

  Verify: `nextest(validate_models)` and the live filters.
- [ ] 3.4 Group check as in 2.5, with `nextest(sidecar|dflash|validate_models|draft_params)`.

## 4. Run loop, reuse and probabilistic verification

- [ ] 4.1 Add `kind`, `driver` and `verify` to `SpeculativeRunStats`, and print them in the debug summary; rename "MTP" in log and error strings (design D8). Verify: `cargo check -p qmt-llama-cpp --no-default-features --features native --tests`.
- [ ] 4.2 Add a `ContextKey` test `changing_the_speculative_type_releases_the_kept_context` next to `switching_speculative_decoding_on_or_off` in `src/slot.rs`: two keys that differ only in kind are unequal, and `acquire` creates a new pair (llama-cpp-context-reuse / Changing the speculative type releases the kept context). Add the *live* test `dflash_request_continues_a_conversation`, modelled on `live_reuse_speculative_greedy_reply_matches_without_the_cache`, with `QMT_LLAMA_DFLASH_TARGET` + `QMT_LLAMA_DFLASH2_MODEL` under `type = "dflash"` (llama-cpp-context-reuse / DFlash request continues a conversation). Verify: `nextest(changing_the_speculative_type_releases_the_kept_context)` and the live filter.
- [ ] 4.3 In `src/tools/sampler.rs`, split `build_standard_sampler` into `standard_chain` plus terminal, and add `DistributionSampler` (design D6). Unit tests:
  - `distribution_matches_greedy_at_temperature_zero_argmax`;
  - the probabilities sum to 1;
  - penalties see the same accepted history.

  Verify: `nextest(distribution_)`.
- [ ] 4.4 Wire rejection verification into `run_speculative` (design D5, D6): `draft_with_candidates`, `verify_rejection`, both chains accept emitted tokens, per-round seed.
  - Pure test `verify_mode_selection` over `(probabilistic, temperature, constrained)`.
  - *Live* tests on `QMT_LLAMA_REUSE_MTP_MODEL`:
    - `greedy_request_ignores_probabilistic_drafting`: output equal with `probabilistic` true and false at temperature 0 (llama-cpp-speculative-decoding / Greedy request ignores probabilistic drafting);
    - `sampled_request_accepts_drafts_by_rejection`: `verify == Rejection` and `accepted <= drafted` (llama-cpp-speculative-decoding / Sampled request accepts drafts by rejection);
    - extend `speculative_decoding_respects_the_tool_grammar` in `src/tools/sampler.rs` into `grammar_constrained_request_verifies_by_match`, with `probabilistic = true`: every token passes the grammar and `verify == Match` (llama-cpp-speculative-decoding / Grammar-constrained request verifies by match).

  Verify: `nextest(verify_mode_selection|grammar_constrained_request_verifies_by_match)` and the live filters.
- [ ] 4.5 Group check as in 2.5, with `nextest(speculative|distribution_|verify_mode)`. Then run the whole package: `cargo nextest run -p qmt-llama-cpp --no-default-features --features native --lib --tests`, and record the counts.

## 5. Media requests

- [ ] 5.1 Remove the `bitmaps.is_empty()` condition and the "MTP is disabled for multimodal requests" warning in `src/generation.rs` (complete and streaming) and `src/tools/generation.rs`. Add `SpeculativeRequest::media` and the media path of design D7: release the slot, own pair, `check_media_chunks`, `eval_chunk` per chunk, `begin` with the text tokens. *Live* tests on `QMT_LLAMA_VISION_MTP_MODEL` + `QMT_LLAMA_VISION_MTP_MMPROJ`, with the image fixture of `tests/multimodal_test.rs`:
  - `image_request_decodes_speculatively`: `rounds >= 1`, `cache_read == 0`, and the non-speculative branch is not taken. Assert this by calling `run_speculative` with media and checking it returns `Ok` (llama-cpp-speculative-decoding / Image request decodes speculatively);
  - `media_request_does_not_keep_its_pair`: after the image request, a text request with the same leading text reports `cache_read == 0` (llama-cpp-speculative-decoding / Media request does not keep its pair).

  Verify: `cargo check -p qmt-llama-cpp --no-default-features --features native --tests`, and the live filters.
- [ ] 5.2 Group check as in 2.5, with `nextest(multimodal|media|speculative)`. Also run `cargo nextest run -p qmt-llama-cpp --no-default-features --features native --test multimodal_test`.

## 6. Docs and changelog

- [ ] 6.1 Update `docs/docs/core/available-providers.md`:
  - a `speculative` row or sub-table in the option table, with `type` values, `model`, `n_max` defaults per type and `probabilistic`;
  - the "Speculative decoding" bullet: DFlash types, sidecar requirement, fit skip and the feature-buffer memory note, probabilistic verification and when it applies, media requests;
  - the sidecar placement bullet now covers DFlash drafts;
  - the LoRA notes say "speculative" rather than "MTP" where they cover both.

  If a docs test lists option keys (`documented_load_options_are_in_the_option_table`), add `speculative.probabilistic` there. Verify: `nextest(documented_)`.
- [ ] 6.2 Add `CHANGELOG.md` "Unreleased" entries: Added (`dflash` / `dflash2` types, `speculative.probabilistic`); Changed, **BREAKING** (media requests use speculative decoding; `SpeculativeType` variants and the `SpeculativeConfig` field). Verify by reading the diff.

## 7. Downstream and validation

- [ ] 7.1 Run `cargo tree -i qmt-llama-cpp --workspace --depth 1` and record the result. For each dependent package, run `cargo check -p <package> --tests` with its CI features; per design there should be none beyond dev-dependencies. Also add a recipe test `draft_model_with_dflash2_type_accepted` in `crates/recipes/src/allowed.rs`, next to `draft_model_without_speculative_refused`: a recipe with `[model] draft` and `config.speculative = { type = "dflash2" }` parses. Run `cargo nextest run -p querymt-recipes -E 'test(/draft_model/)'`.
- [ ] 7.2 Run `openspec validate add-dflash-speculative --strict`.
