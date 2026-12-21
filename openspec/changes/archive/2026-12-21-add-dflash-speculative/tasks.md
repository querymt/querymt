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
- [x] 1.2 Rename the module `src/mtp.rs` to `src/speculative.rs`, and `run_mtp` / `MtpRequest` / `MtpRunStats` to `run_speculative` / `SpeculativeRequest` / `SpeculativeRunStats`. Move `src/pair.rs` and `src/slot.rs` to the `llama_cpp_2::speculative::{Speculative, SpeculativeParams, SpeculativeKind, SpeculativeError}` API, with no behavior change. Verify: `cargo check -p qmt-llama-cpp --no-default-features --features native --tests` passes, and the existing `nextest(speculative_request_continues_a_conversation|rejected_drafts_are_not_kept|draft_state_cannot_be_restored|switching_speculative_decoding_on_or_off)` pass (llama-cpp-context-reuse / Speculative request continues a conversation, / Rejected drafts are not kept, / Draft state cannot be restored, / Switching speculative decoding on or off).
  - `mtp.rs` moved to `speculative.rs` with a plain `mv` (a user `git commit` held `.git/index.lock`), so git sees a delete plus an add until staged. `lora.rs`'s source-listing guard and a `provider.rs` doc comment follow the new name.
  - `cargo check -p qmt-llama-cpp --no-default-features --features native --tests`: pass.
  - `cargo nextest run -p qmt-llama-cpp --no-default-features --features native --lib --tests -E 'test(/speculative_request_continues_a_conversation|rejected_drafts_are_not_kept|draft_state_cannot_be_restored|switching_speculative_decoding_on_or_off/)'`: 4 run, 4 passed, 529 skipped.

## 2. Configuration

- [x] 2.1 Add `SpeculativeType::Dflash` (alias `draft-dflash`) and `Dflash2` (alias `draft-dflash2`) in `src/config.rs` (design D1). Add parse tests:
  - `dflash_type_accepted` (llama-cpp-speculative-decoding / dflash type accepted);
  - `dflash2_type_accepted` (llama-cpp-speculative-decoding / dflash2 type accepted);
  - `unknown_speculative_type_rejected` (llama-cpp-speculative-decoding / Unknown speculative type rejected);
  - `draft_dflash2_spelling_selects_dflash2` (llama-cpp-model-loading / draft-dflash2 spelling selects DFlash2).

  Keep `draft_mtp_spelling_selects_mtp` (llama-cpp-model-loading / draft-mtp spelling selects MTP). Verify: `nextest(dflash_type_accepted|dflash2_type_accepted|unknown_speculative_type_rejected|draft_dflash2_spelling_selects_dflash2|draft_mtp_spelling_selects_mtp)`.
  - 5 of 5 pass. `speculative.type` and `speculative.probabilistic` use `deserialize_with` helpers so a JSON/TOML error names the key (serde's own error names only the variant or position). `tests/integration_test.rs` `test_speculative_config_requires_supported_type` asserted `draft-dflash` was unsupported; it now rejects `eagle3` and checks the four DFlash spellings parse.
- [x] 2.2 Reject a DFlash type without `speculative.model` in the config validation that already calls `speculative.params()` (design D1). Test `dflash_without_a_draft_model_rejected`: assert the error names `speculative.model`, and that `provider::resolve_lora_paths` / the fetch closure is never called (llama-cpp-speculative-decoding / DFlash without a draft model rejected). Verify: `nextest(dflash_without_a_draft_model_rejected)`.
  - Pass. The check is `SpeculativeConfig::check_model`, called from `validate_load_options` before `params(None)`; it runs before any fetch.
- [x] 2.3 Add `SpeculativeConfig::probabilistic: Option<bool>`, and add it to `SpecKey` in `src/slot.rs`. Tests:
  - `probabilistic_drafting_off_by_default`: unset reads as `false`, and the run's verify mode is `Match` (asserted on the verify-mode helper of design D5) (llama-cpp-speculative-decoding / Probabilistic drafting off by default);
  - `non_boolean_probabilistic_rejected`, in TOML and JSON (llama-cpp-speculative-decoding / Non-boolean probabilistic rejected);
  - an accepted-value test, `probabilistic_true_is_read`.

  Verify: `nextest(probabilistic_drafting_off_by_default|non_boolean_probabilistic_rejected|probabilistic_true_is_read)`.
  - 3 of 3 pass, plus `slot::tests::probabilistic_is_part_of_the_kept_context_key` (unset and `false` give equal keys, `true` differs). The verify-mode helper is `speculative::verify_mode` / `Verify`; it carries a `cfg_attr(not(test), expect(dead_code))` that task 4.4 must remove when `run_speculative` uses it.
- [x] 2.4 Make `SpeculativeConfig::params` take the draft block size and return the clamp (design D1). Unit tests:
  - `dflash_draft_length_defaults_to_the_block`: block 16, no `n_max`, gives 15 (llama-cpp-speculative-decoding / DFlash draft length defaults to the block);
  - `large_dflash_draft_length_clamped`: `n_max = 64`, block 16, gives 15, with the clamp reported (llama-cpp-speculative-decoding / Large DFlash draft length clamped);
  - `mtp_draft_length_default_kept` (llama-cpp-speculative-decoding / MTP draft length default kept).

  Keep `speculative_params_validate_bounds`. Verify: `nextest(dflash_draft_length_defaults_to_the_block|large_dflash_draft_length_clamped|mtp_draft_length_default_kept|speculative_params_validate_bounds)`.
  - 4 of 4 pass, plus `dflash_config_check_skips_the_block_default` (no block size at config time: the DFlash default and limit are skipped). `params(block_size)` returns `(SpeculativeParams, Option<NMaxClamp>)`; `run_speculative` logs the clamp once and feeds the target sizing from the effective `n_max`.
- [x] 2.5 Group check: `cargo check -p qmt-llama-cpp --no-default-features --features native --tests`, then `nextest(speculative|dflash|probabilistic)`, then `cargo fmt -p qmt-llama-cpp -- --check`, then `cargo clippy -p qmt-llama-cpp --no-default-features --features native --all-targets -- -D warnings`.
  - `cargo check -p qmt-llama-cpp --no-default-features --features native --tests`: pass. `nextest(speculative|dflash|probabilistic)`: 28 run, 28 passed, 519 skipped. `cargo fmt -p qmt-llama-cpp -- --check`: clean. `cargo clippy -p qmt-llama-cpp --no-default-features --features native --all-targets -- -D warnings`: clean.

## 3. Loading, validation and contexts

- [x] 3.1 In `src/provider.rs`:
  - `sidecar_model_params` takes the kind and sets `with_load_mtp(true)` only for MTP;
  - `ModelCacheKey` gains the kind (design D2).

  Tests:
  - `dflash_target_loads_without_mtp_tensors`: target params for a DFlash config have `load_mtp` off, the sidecar params too, and an MTP sidecar keeps it on (llama-cpp-speculative-decoding / DFlash target loads without MTP tensors);
  - `dflash_sidecar_skips_the_fit`: `fit_settings` is `None` and the warning names the sidecar, like `sidecar_mtp_model_skips_the_fit` (llama-cpp-speculative-decoding / DFlash sidecar skips the fit).

  Keep `sidecar_key_carries_its_path_and_gpu_layers` and extend it with the kind. Verify: `nextest(dflash_target_loads_without_mtp_tensors|dflash_sidecar_skips_the_fit|sidecar_)`.
  - `nextest(dflash_target_loads_without_mtp_tensors|dflash_sidecar_skips_the_fit|sidecar_)`: all pass (with 3.2: 11 run, 11 passed, 539 skipped). `ModelCacheKey` carries `sidecar_kind: SpeculativeType` (not optional: it is `mtp` when `speculative` is unset, where there is no sidecar to load).
- [x] 3.2 Add the DFlash draft reference test `dflash_draft_reference_fetched_like_the_model` next to `sidecar_tag_resolves_like_the_model_tag`. Using the fake fetch closure, assert that the explicit `hf:` file is fetched at the configured `revision` and that no tag resolution runs (hf-gguf-model-resolution / DFlash draft reference fetched like the model). Verify: `nextest(dflash_draft_reference_fetched_like_the_model|sidecar_tag_resolves_like_the_model_tag)`.
  - `nextest(dflash_draft_reference_fetched_like_the_model|sidecar_tag_resolves_like_the_model_tag)`: pass. The fake fetch closure resolves its reference with `resolve_hf_model(model, false, revision)`, which sends a file reference at a revision nowhere, so the exact file, repo and revision `29b3d2c3` are asserted from its result; a tag at a revision is refused.
- [x] 3.3 Implement kind-aware `validate_models` (design D2) and `ContextSettings::draft_params(kind, …)` (design D3). Compute the effective `n_max` from `dflash_block_size()` before the target params, and log the clamp once.
  - Unit test the validation dispatch with a small pure helper over `(kind, DflashVariant, compatible)`.
  - *Live* tests on `QMT_LLAMA_DFLASH_TARGET` with:
    - a non-DFlash draft (`QMT_LLAMA_REUSE_MODEL`): `non_dflash_draft_rejected` (llama-cpp-speculative-decoding / Non-DFlash draft rejected);
    - `QMT_LLAMA_DFLASH_MODEL` under `dflash2`: `dflash_draft_for_dflash2_rejected` (llama-cpp-speculative-decoding / DFlash draft for dflash2 rejected);
    - `QMT_LLAMA_DFLASH2_MODEL` under `dflash`: `dflash_runs_a_dflash2_draft`, asserting `stats.driver == Dflash2` and `rounds >= 1` (llama-cpp-speculative-decoding / dflash runs a DFlash2 draft).

  Verify: `nextest(validate_models)` and the live filters.
  - Unit: `validate_models_dispatch_over_kind_variant_and_compatibility` (pure `check_dflash_draft` over every kind/variant pair and the compatibility flag), `dflash_draft_context_is_a_default_context`. Pass.
  - Live, run on real models with `QMT_RUN_LIVE_LLAMA_REUSE=1`, `QMT_LLAMA_REUSE_STRICT=1`: target `unsloth/Qwen3.5-9B-GGUF` `Qwen3.5-9B-Q5_K_M.gguf` (`QMT_LLAMA_DFLASH_TARGET`); draft `onion515/Qwen3.5-9B-DFlash-GGUF` `qwen3.5-9b-dflash-Q4_K_M.gguf` (`QMT_LLAMA_DFLASH_MODEL`); draft `oneiron-dev/Qwen3.5-9B-DFlash2-GGUF` `qwen3.5-9b-dflash2-Q4_K_M.gguf` (`QMT_LLAMA_DFLASH2_MODEL`); `Qwen3.5-0.8B-Q4_0.gguf` from `unsloth/Qwen3.5-0.8B-MTP-GGUF` as the non-DFlash model (`QMT_LLAMA_REUSE_MODEL`). `cargo nextest run -p qmt-llama-cpp --no-default-features --features native --lib --run-ignored only --no-capture -E 'test(/live_speculative/)'`: 5 run, 5 passed: `non_dflash_draft_rejected` (error names `dflash` and found type `none`, no token), `dflash_draft_for_dflash2_rejected` (names `dflash2`, found `dflash`), `dflash_runs_a_dflash2_draft` (`driver = Dflash2`, 8 rounds, 108 drafted, 40 accepted), plus `dflash_runs_a_plain_dflash_draft` (`driver = Dflash`, 10 rounds, 132 drafted, 38 accepted) and the 4.2 conversation test.
  - Two findings from the live runs. (1) The plain DFlash GGUF of `magnitudedev/Qwen3.5-4B-DFlash-GGUF` does not load in the pinned llama.cpp b13568 (`key dflash.attention.causal has wrong type arr but expected type bool`); it is that file, not the provider, so another draft was used. (2) A plain DFlash draft ran but drafted 0 tokens in every round, because the draft context allowed one output per sequence; fixed in `ContextSettings::draft_params` and recorded in design D3.
- [x] 3.4 Group check as in 2.5, with `nextest(sidecar|dflash|validate_models|draft_params)`.
  - `cargo check ... --tests`: pass. `nextest(sidecar|dflash|validate_models|draft_params)` plus the new context test: 22 run, 22 passed, 536 skipped. `cargo fmt -p qmt-llama-cpp -- --check`: clean. `cargo clippy -p qmt-llama-cpp --no-default-features --features native --all-targets -- -D warnings`: clean.

## 4. Run loop, reuse and probabilistic verification

- [x] 4.1 Add `kind`, `driver` and `verify` to `SpeculativeRunStats`, and print them in the debug summary; rename "MTP" in log and error strings (design D8). Verify: `cargo check -p qmt-llama-cpp --no-default-features --features native --tests`.
  - `cargo check ... --tests`: pass. `SpeculativeRunStats` gains `kind`, `driver: Option<DflashVariant>` (`None` for MTP) and `verify` (always `Match` until 4.4), has a constructor instead of `Default`, and the debug summary prints all three. Log and error strings say `speculative ({kind})`; `validate_mtp_models` keeps its MTP wording.
- [x] 4.2 Add a `ContextKey` test `changing_the_speculative_type_releases_the_kept_context` next to `switching_speculative_decoding_on_or_off` in `src/slot.rs`: two keys that differ only in kind are unequal, and `acquire` creates a new pair (llama-cpp-context-reuse / Changing the speculative type releases the kept context). Add the *live* test `dflash_request_continues_a_conversation`, modelled on `live_reuse_speculative_greedy_reply_matches_without_the_cache`, with `QMT_LLAMA_DFLASH_TARGET` + `QMT_LLAMA_DFLASH2_MODEL` under `type = "dflash"` (llama-cpp-context-reuse / DFlash request continues a conversation). Verify: `nextest(changing_the_speculative_type_releases_the_kept_context)` and the live filter.
  - `nextest(changing_the_speculative_type_releases_the_kept_context)`: pass (keys differing only in type are unequal, `draft-dflash` equals `dflash`, and acquiring with another type drops the kept pair before creating a new one). Live `dflash_request_continues_a_conversation` on the 9B target and the DFlash2 draft, with `QMT_LLAMA_REUSE_STRICT=1`: pass. The second request reused 979 of its 1065 prompt tokens (`cache_read = 979`, `input_tokens = 86`), and its greedy reply equals the reply without the cache (217 chars). The model reasons within the 64-token budget, so the test compares reasoning plus text (`ask_any`) instead of text alone.
- [x] 4.3 In `src/tools/sampler.rs`, split `build_standard_sampler` into `standard_chain` plus terminal, and add `DistributionSampler` (design D6). Unit tests:
  - `distribution_matches_greedy_at_temperature_zero_argmax`;
  - the probabilities sum to 1;
  - penalties see the same accepted history.

  Verify: `nextest(distribution_)`.
  - `nextest(distribution_)`: 3 run, 3 passed. `build_standard_sampler` is now `standard_chain(n_vocab, params)` (penalties, top-k, top-p, min-p, temperature) plus `terminal(params)`; `DistributionSampler` holds a second instance of the chain and `p` softmaxes what it leaves. It takes `n_vocab` internally, so its tests run on raw logits without a model. `cargo fmt --check` and `cargo clippy --all-targets -D warnings`: clean. `DistributionSampler::new` / `p` carry a narrow `expect(dead_code)` that task 4.4 must remove when `run_speculative` uses them.
- [x] 4.4 Wire rejection verification into `run_speculative` (design D5, D6): `draft_with_candidates`, `verify_rejection`, both chains accept emitted tokens, per-round seed.
  - Pure test `verify_mode_selection` over `(probabilistic, temperature, constrained)`.
  - *Live* tests on `QMT_LLAMA_REUSE_MTP_MODEL`:
    - `greedy_request_ignores_probabilistic_drafting`: output equal with `probabilistic` true and false at temperature 0 (llama-cpp-speculative-decoding / Greedy request ignores probabilistic drafting);
    - `sampled_request_accepts_drafts_by_rejection`: `verify == Rejection` and `accepted <= drafted` (llama-cpp-speculative-decoding / Sampled request accepts drafts by rejection);
    - extend `speculative_decoding_respects_the_tool_grammar` in `src/tools/sampler.rs` into `grammar_constrained_request_verifies_by_match`, with `probabilistic = true`: every token passes the grammar and `verify == Match` (llama-cpp-speculative-decoding / Grammar-constrained request verifies by match).

  Verify: `nextest(verify_mode_selection|grammar_constrained_request_verifies_by_match)` and the live filters.
  - `run_speculative` now computes `verify = verify_mode(probabilistic, temperature, sampler.is_some())` (a request with its own sampler, a grammar or schema, is constrained, design D5) and records it in the stats. Rejection rounds call `draft_with_candidates` and `verify_rejection`; position `i` first accepts `drafts[i-1]` on the `DistributionSampler`, so penalties see the accepted history. After the round both the sampler and the distribution chain accept the next token. The seed of a round is `SamplingParams::seed` times a golden-ratio constant plus the round number, shared by drafter and verifier. Accepted drafts are cut after the first end-of-generation token, so the kept tokens and both contexts agree. The temporary `expect(dead_code)` markers on `verify_mode`, `DistributionSampler`, `new` and `p` are removed.
  - `nextest(verify_mode_selection|distribution_|speculative)`: 22 run, 22 passed. `cargo fmt --check` and `cargo clippy --all-targets -D warnings`: clean.
  - Live, `QMT_RUN_LIVE_LLAMA_REUSE=1 QMT_LLAMA_REUSE_MTP_MODEL=<Qwen3.5-0.8B-Q4_0.gguf of unsloth/Qwen3.5-0.8B-MTP-GGUF>`: `greedy_request_ignores_probabilistic_drafting` pass (both runs `verify = Match`, the same 48 tokens, 14 rounds, 40 drafted, 34 accepted); `sampled_request_accepts_drafts_by_rejection` pass (`verify = Rejection`, 18 rounds, 52 drafted, 30 accepted, 48 delivered).
  - `QMT_RUN_LIVE_LLAMA_MTP=1 QMT_LLAMA_VOCAB_DOWNLOAD=1`: `grammar_constrained_request_verifies_by_match` (the old `speculative_decoding_respects_the_tool_grammar`, now with `probabilistic = true`) pass for both grammar backends: a sampled request (temperature 0.8) with the tool grammar has `verify = Match`, and every delivered token passes a fresh grammar.
- [x] 4.5 Group check as in 2.5, with `nextest(speculative|distribution_|verify_mode)`. Then run the whole package: `cargo nextest run -p qmt-llama-cpp --no-default-features --features native --lib --tests`, and record the counts.
  - `nextest(speculative|distribution_|verify_mode)`: 22 run, 22 passed. `cargo fmt --check` and `cargo clippy --all-targets -D warnings`: clean.
  - Whole package (`--lib --tests --no-fail-fast`): 526 run, 525 passed, 1 failed, 37 skipped (live tests).
  - The failure is `test_vocab::tests::offline_run_skips_real_tokenizer_checks`, which fails the same way under `cargo test`. Its fake fetch host `http://127.0.0.1:1` makes the test's `curl` subprocess return success with 0 bytes in this environment (a debug print showed `got=0`), so it reports `PinnedFileChanged` instead of a skip; run by hand, the same `curl` exits 7. This change does not touch `test_vocab.rs`. I did not run the test on a clean `HEAD`, so "fails without this change" is not confirmed.
  - The full run found one failure of ours: `test_config_schema_generation` still asserted that `draft-dflash` is absent from the config schema. It now asserts that `dflash`, `dflash2` and `probabilistic` are present and `eagle3` is not. It passes.

## 5. Media requests

- [x] 5.1 Remove the `bitmaps.is_empty()` condition and the "MTP is disabled for multimodal requests" warning in `src/generation.rs` (complete and streaming) and `src/tools/generation.rs`. Add `SpeculativeRequest::media` and the media path of design D7: release the slot, own pair, `check_media_chunks`, `eval_chunk` per chunk, `begin` with the text tokens. *Live* tests on `QMT_LLAMA_VISION_MTP_MODEL` + `QMT_LLAMA_VISION_MTP_MMPROJ`, with the image fixture of `tests/multimodal_test.rs`:
  - `image_request_decodes_speculatively`: `rounds >= 1`, `cache_read == 0`, and the non-speculative branch is not taken. Assert this by calling `run_speculative` with media and checking it returns `Ok` (llama-cpp-speculative-decoding / Image request decodes speculatively);
  - `media_request_does_not_keep_its_pair`: after the image request, a text request with the same leading text reports `cache_read == 0` (llama-cpp-speculative-decoding / Media request does not keep its pair).

  Verify: `cargo check -p qmt-llama-cpp --no-default-features --features native --tests`, and the live filters.
  - `cargo check --tests` and `cargo clippy --all-targets -D warnings`: clean. The `bitmaps.is_empty()` condition and the "MTP is disabled for multimodal requests" warning are gone from `generation.rs` (complete and streaming), `tools/generation.rs` and `tools/streaming.rs`; each passes its `MediaInputs` on as `SpeculativeRequest::media`.
  - `run_speculative` refuses images without a projector with the message of the plain path, then locks the multimodal context, tokenizes, and runs `check_media_chunks` before anything is released or created. A request with media releases the slot, creates a pair of its own (`n_ubatch = n_batch`, through the new `has_multimodal` argument of `mtp_target_params`), calls `eval_chunk` per chunk with `logits_last` on the last one, and calls `begin` with the text tokens. `pending_position` starts at the position the last chunk returned, and the pair is dropped afterwards instead of being cut back with `finish_run`.
  - Deviation from D7: the context is sized from `MtmdInputChunks::total_tokens` (the cells the prompt fills, as the plain media path does), not `total_positions`, which is smaller for M-RoPE images and would under-size the context. `SpeculativeRequest::media` is a `MediaInputs`, not an `Option<MediaPrompt>`; the empty default means no media.
  - Live, with `unsloth/Qwen3.5-0.8B-MTP-GGUF` (`Qwen3.5-0.8B-Q4_0.gguf`, bundled MTP layers) and its `mmproj-F16.gguf` (downloaded with `hf download`), image `tests/fixtures/lossy_128x96.webp` for the provider request and a generated 64x64 bitmap for the direct call: `image_request_decodes_speculatively` pass (direct `run_speculative` call: `Ok`, 26 rounds, 75 drafted, 21 accepted, 27 input tokens, `cache_read = 0`; the same request through `chat` answers that it is "a single, solid red circle", so the image reached the model). `media_request_does_not_keep_its_pair` pass: a text request has `cache_read = 979` on its repeat, the image request has 0, and the next text request has 0 again.
- [x] 5.2 Group check as in 2.5, with `nextest(multimodal|media|speculative)`. Also run `cargo nextest run -p qmt-llama-cpp --no-default-features --features native --test multimodal_test`.
  - `nextest(multimodal|media|speculative)`: 44 run, 44 passed. `--test multimodal_test`: 6 run, 6 passed (its live-model tests return early without `TEST_VL_MODEL`, so they pass without running a model). `cargo fmt --check`: clean.
  - Whole package: 526 run, 525 passed, 1 failed (`test_vocab::tests::offline_run_skips_real_tokenizer_checks`, the environment failure recorded under 4.5), 39 skipped.
  - Regression run of the live tests the new flow touches: with the 9B target, `dflash_runs_a_dflash2_draft`, `dflash_runs_a_plain_dflash_draft`, `dflash_request_continues_a_conversation` and the two rejection tests of 4.1 pass; the greedy and sampled MTP tests pass with `QMT_LLAMA_REUSE_MTP_MODEL` set.
  - `live_reuse_speculative_conversation` and `live_reuse_speculative_greedy_reply_matches_without_the_cache` fail on the 0.8B Qwen3.5 model only because its 64-token budget goes to reasoning and the `ask` helper requires reply text ("the reply has no text"); they need a non-reasoning MTP model, which I do not have locally. The reuse path they cover is exercised by `dflash_request_continues_a_conversation` and the repeat request of `media_request_does_not_keep_its_pair`.

## 6. Docs and changelog

- [x] 6.1 Update `docs/docs/core/available-providers.md`:
  - a `speculative` row or sub-table in the option table, with `type` values, `model`, `n_max` defaults per type and `probabilistic`;
  - the "Speculative decoding" bullet: DFlash types, sidecar requirement, fit skip and the feature-buffer memory note, probabilistic verification and when it applies, media requests;
  - the sidecar placement bullet now covers DFlash drafts;
  - the LoRA notes say "speculative" rather than "MTP" where they cover both.

  If a docs test lists option keys (`documented_load_options_are_in_the_option_table`), add `speculative.probabilistic` there. Verify: `nextest(documented_)`.
  - Added the `speculative` row to the option table (`type` values and aliases, `model`, `n_max` defaults per type: 3 for `mtp`, the block size minus one for DFlash, with the clamp, `n_min`, `p_min`, `probabilistic`), a "Speculative decoding" subsection (verification by match and by rejection and when each applies, media requests, reuse), the DFlash types, sidecar requirement, fit skip and feature-buffer memory note in the "Speculative decoding" bullet, the sidecar placement bullet and the fit-skip bullet, and "speculative" for "MTP" in the LoRA, grammar and `load_mode`/`check_tensors` notes. `documented_load_options_are_in_the_option_table` now checks the `speculative` row and its `dflash2`, `probabilistic`, `n_max` and `draft-dflash2` keys. `nextest(documented_)`: 6 run, 6 passed.
  - Not claimed in the docs, because I did not measure it: that probabilistic verification raises the acceptance rate. The recipe key list (`SPECULATIVE_KEYS` in `crates/recipes/src/allowed.rs`) does not contain `probabilistic`, so a recipe cannot set it yet; the spec does not ask for it, so I left it.

- [x] 6.2 Add `CHANGELOG.md` "Unreleased" entries: Added (`dflash` / `dflash2` types, `speculative.probabilistic`); Changed, **BREAKING** (media requests use speculative decoding; `SpeculativeType` variants and the `SpeculativeConfig` field). Verify by reading the diff.
  - `CHANGELOG.md` "Unreleased": Added, DFlash types and `speculative.probabilistic`; Changed, **BREAKING**, media requests use speculative decoding, and the `SpeculativeType` variants and `SpeculativeConfig` field of the Rust API (with the llama.cpp b13568 bump). Read in the diff.

## 7. Downstream and validation

- [x] 7.1 Run `cargo tree -i qmt-llama-cpp --workspace --depth 1` and record the result. For each dependent package, run `cargo check -p <package> --tests` with its CI features; per design there should be none beyond dev-dependencies. Also add a recipe test `draft_model_with_dflash2_type_accepted` in `crates/recipes/src/allowed.rs`, next to `draft_model_without_speculative_refused`: a recipe with `[model] draft` and `config.speculative = { type = "dflash2" }` parses. Run `cargo nextest run -p querymt-recipes -E 'test(/draft_model/)'`.
  - `cargo tree -i qmt-llama-cpp --workspace --depth 1` lists only `qmt-llama-cpp` itself, with and without dev dependencies, and no `Cargo.toml` other than its own names it, so there is no dependent to check. `cargo check -p qmt-llama-cpp --tests` (default features, which include `common`) and `querymt-recipes` build.
  - `draft_model_with_dflash2_type_accepted` added in `crates/recipes/src/allowed.rs` (it covers `dflash` and `dflash2`). `nextest(draft_model)` in `querymt-recipes`: 3 run, 3 passed.
  - `--no-default-features --features api` does not build, on `llama_cpp_2::mtmd` imports in `generation.rs` and `multimodal.rs` that this change did not add, and on `llama_cpp_2::speculative` in `config.rs`, which needs `common` the same way; `native` and `cuda`/`metal`/`rocm`/`vulkan` all include `common`.

- [x] 7.2 Run `openspec validate add-dflash-speculative --strict`.
  - `openspec validate add-dflash-speculative --strict`: "Change 'add-dflash-speculative' is valid".
