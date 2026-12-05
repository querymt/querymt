# Tasks

Notation:
- Scenarios are cited as `<capability> / <Scenario name>`.
- `PROVIDER` means `cargo nextest run -p qmt-llama-cpp --no-default-features --features native`.
- `FORK` means `cargo nextest run -p llama-cpp-2 --features common`, run in `/Users/wiking/qmt/llama-cpp-rs`.
- Live checks load real GGUF files. They are `#[ignore = "live: …"]` and skip unless `QMT_RUN_LIVE_LLAMA_LOAD=1` and `QMT_LLAMA_TEST_MODEL` / `QMT_LLAMA_TEST_SPLIT_MODEL` / `QMT_LLAMA_TEST_MTP_MODEL` name local files. This follows the `QMT_RUN_LIVE_LLAMA_LORA` pattern in `crates/providers/llama-cpp/src/lora.rs`.

## 1. llama-cpp-2 fork APIs (`querymt/llama-cpp-rs`)

- [x] 1.1 In `/Users/wiking/qmt/llama-cpp-rs`, create branch `feat/load-options` from `da7edcb` (the commit pinned by `crates/providers/llama-cpp/Cargo.toml`). Leave the uncommitted edits on `feat/prebuilt` untouched. Verify `git log -1` shows `da7edcb` as the parent and `git status` on the new branch is clean.
- [x] 1.2 Add `LlamaLoadMode` (`Auto`, `None`, `Mmap`, `Mlock`, `MmapMlock`, `DirectIo`) with `LlamaModelParams::with_load_mode` / `load_mode()`, keeping `with_use_mmap` / `with_use_mlock` working on top of it. Verify with `FORK -E 'test(/load_mode/)'`: a round-trip test for each variant, and a test that `with_use_mmap(false)` after `with_load_mode(MmapMlock)` yields `Mlock`.
- [x] 1.3 Add `LlamaLazyMode` (`Off`, `Auto`, `On`) with `with_lazy_mode` / `lazy_mode()`. Verify with `FORK -E 'test(/lazy_mode/)'` round-trip tests.
- [x] 1.4 Add owned buffer-type overrides:
  - `llama_cpp_2::buffer_types() -> Vec<(String, BufferType)>`, built from each device's default buffer type like `parse_tensor_buffer_overrides` in `common/arg.cpp`;
  - `LlamaModelParams::add_buft_override(&mut self, pattern: &str, buft: BufferType) -> Result<(), BuftOverrideError>`, which stores the pattern as an owned `CString` and rejects a pattern `std::regex` cannot compile, through a new `extern "C"` helper in `wrapper_common.cpp` that returns the regex error message.

  Verify with `FORK -E 'test(/buft_override/)'`:
  - `buffer_types()` contains `CPU`;
  - patterns are kept in insertion order (`tensor_buft_override_patterns`) after the source `String` is dropped;
  - `"blk.(0"` returns an error carrying the regex message.
- [x] 1.5 Add `LlamaModel::load_from_splits(backend, paths: &[impl AsRef<Path>], params)` over `llama_model_load_from_splits`, with the same error type as `load_from_file`. Verify with `FORK -E 'test(/load_from_splits/)'` that an empty path list and a non-existent path both return errors. Add a live load of a two-part split model, ignored by default.
- [x] 1.6 Add `LlamaContextParams::with_moe_cache_size(bytes: usize)` / `moe_cache_size()` and `with_moe_cache_cpu_share(f32)` / `moe_cache_cpu_share()`. Verify with `FORK -E 'test(/moe_cache/)'` round-trip tests, and that the defaults equal `llama_context_default_params()`.
- [x] 1.7 Extend the fit:
  - `llama_rs_fit_params` (`wrapper_common.cpp/.h`) takes `const char * const * paths, size_t n_paths` and an optional extra model of plain data: paths, `shares_model`, draft `llama_model_params`, draft `llama_context_params`. The C++ side builds `common_fit_extra_model`.
  - `LlamaModelParams::fit_params` takes `paths: &[&CStr]` and `extra: Option<FitExtraModel<'_>>`. It copies preset user overrides to the front of the output buffer instead of clearing them, so upstream sees them as user-set (design D1.6, D7).

  Verify with `FORK -E 'test(/fit_params/)'`:
  - preset override patterns survive a call that fails on a missing path;
  - an empty `paths` is rejected.

  Add a live test (ignored) that fits `QMT_LLAMA_TEST_MTP_MODEL` with an MTP extra and gets `Ok`.
- [x] 1.8 Run `cargo fmt --check` and `cargo clippy --all-targets --features common -- -D warnings` in the fork. Push `feat/load-options` to `querymt/llama-cpp-rs`. Verify that the remote branch exists and its head commit contains 1.2–1.7.

  - Note: the fork was on `feat/new_params` (clean tracked tree) at `da7edcb`, so `feat/load-options` branches from that same commit; `feat/prebuilt` was not touched.
  - Done: `cargo fmt --check` passes; `cargo nextest run -p llama-cpp-2 --features common` 77 passed / 30 skipped (live); `cargo test --doc` 90 passed / 3 ignored; branch pushed as `f523318`.
  - Open: `cargo clippy --all-targets --features common -- -D warnings` cannot pass on the base commit either (errors in untouched `llama-cpp-sys-2/src/lib.rs`: `FILE` acronym, items after test module; crate-wide pedantic warnings in `llama-cpp-2`). Checked that no warning lies in the new code. Decision: the baseline is not fixed in this change; the task is ticked with the clippy criterion narrowed to "no warning in the new code".
  - Live checks run: `load_from_splits_live_two_part_model` passed on `Qwen3.8-Flash-Next-Uncensored-Q2_K` parts 1+2 (env `LLAMA_TEST_SPLIT_MODEL`, `LLAMA_TEST_SPLIT_MODEL_PART2`). `fit_params_live_mtp_extra_model` (env `LLAMA_TEST_MTP_MODEL`) was run later, see note 7.2.

## 2. Shard references and first-part-only downloads (`querymt-provider-common`)

- [x] 2.1 Move the provider's `llama-cpp-2` git dependency to the `feat/load-options` commit (`crates/providers/llama-cpp/Cargo.toml`, `Cargo.lock`). Verify `cargo check -p qmt-llama-cpp --no-default-features --features native` succeeds with no provider code changes.
  - Note 2.1: the fork's `fit_params` signature changed (1.7), so the one call in `fit_target_params` needed `&[path], None` to compile. Behaviour is unchanged; group 6 reworks the call. `Cargo.lock` only moves `llama-cpp-2` / `llama-cpp-sys-2` to `feat/load-options#f523318c`. `cargo check -p qmt-llama-cpp --no-default-features --features native` passes.
- [x] 2.2 Add `parse_file_ref(raw)` to `crates/provider-common/src/lib.rs`. It accepts a local path, `hf:<owner>/<repo>:<path>` and `<owner>/<repo>:<path>`, with any extension and never a tag. A repo without `:<path>` is an error. Covers:
  - `llama-cpp-model-loading / Engram shard from Hugging Face is accepted` (parse part);
  - `llama-cpp-model-loading / Shard repo without path rejected` (parse part).

  Verify with `cargo nextest run -p querymt-provider-common -E 'test(/engram_shard_from_hugging_face_is_accepted|shard_repo_without_path_rejected/)'`.
- [x] 2.3 In `crates/provider-common/src/hf_gguf.rs`, add a way to download only the first part of resolved `HfModelFiles` at the pinned revision. Unit-test it through `download_core` with a fake fetch that records requested files. Covers:
  - `hf-gguf-model-resolution / Shards replace the later split parts`;
  - `hf-gguf-model-resolution / Shards with a reference to a later part fetch the first part`.

  Verify with `cargo nextest run -p querymt-provider-common -E 'test(/shards_replace_the_later_split_parts|shards_with_a_reference_to_a_later_part_fetch_the_first_part/)'`. Also verify the existing `split_parts_*` and resolution tests still pass: `cargo nextest run -p querymt-provider-common`.
- [x] 2.4 Run `cargo fmt -p querymt-provider-common -- --check` and `cargo clippy -p querymt-provider-common --all-targets -- -D warnings`. Verify both pass.

  - Note 2.2-2.4: `parse_file_ref` (lib.rs) and `HfModelFiles::first_part_only` / `download_hf_first_part_sync` (hf_gguf.rs). `cargo nextest run -p querymt-provider-common`: 52 passed, 3 skipped (the 4 new tests pass by name). `cargo fmt -p querymt-provider-common -- --check` and `cargo clippy -p querymt-provider-common --all-targets -- -D warnings` pass.

## 3. Provider configuration (`qmt-llama-cpp` `config.rs`)

- [x] 3.1 Add the config fields with doc comments and JSON Schema:
  - `load_mode` and `lazy_mode` (enums with llama.cpp spellings, `mmap+mlock` via rename);
  - `override_tensor: Vec<String>`;
  - `shards: Vec<String>` with `#[serde(alias = "ple")]`;
  - `moe_cache_mib: Option<u32>`, `moe_cache_cpu_share: Option<f32>`;
  - the `draft-mtp` alias on `SpeculativeType::Mtp`.

  Parse `override_tensor` entries into `(pattern, buffer)` by splitting at the last `=`. Covers:
  - `llama-cpp-model-loading / Load mode unset keeps the llama.cpp default` (parse);
  - `llama-cpp-model-loading / Load mode with mlock spelling is accepted`;
  - `llama-cpp-model-loading / Unknown load mode rejected`;
  - `llama-cpp-model-loading / Lazy mode unset keeps the llama.cpp default` (parse);
  - `llama-cpp-model-loading / Unknown lazy mode rejected`;
  - `llama-cpp-model-loading / Override entry without separator rejected`;
  - `llama-cpp-model-loading / Override omitted changes no placement`;
  - `llama-cpp-model-loading / Ple alias is accepted`;
  - `llama-cpp-model-loading / MoE cache unset is disabled` (parse);
  - `llama-cpp-model-loading / draft-mtp spelling selects MTP`.

  Verify with `PROVIDER -E 'test(/load_mode|lazy_mode|override_entry|override_omitted|ple_alias|moe_cache_unset|draft_mtp_spelling/)'`.
- [x] 3.2 Add the semantic checks that run before any download:
  - `lazy_mode = on` with a non-mmap `load_mode`;
  - `moe_cache_cpu_share` outside 0.0–1.0;
  - both `shards` and `ple` set. Detect this from the raw config map, because serde folds the alias.

  Covers:
  - `llama-cpp-model-loading / Lazy mode on without mmap rejected`;
  - `llama-cpp-model-loading / Lazy mode on with default load mode accepted`;
  - `llama-cpp-model-loading / MoE cache CPU share out of range rejected`;
  - `llama-cpp-model-loading / Shards and ple together rejected`.

  Verify with `PROVIDER -E 'test(/lazy_mode_on_without_mmap_rejected|lazy_mode_on_with_default_load_mode_accepted|moe_cache_cpu_share_out_of_range_rejected|shards_and_ple_together_rejected/)'`. Use a non-existent HF model in these tests, so a passing test also shows nothing was downloaded.
- [x] 3.3 Document every new key in the llama.cpp option table of `docs/docs/core/available-providers.md`: type, default, accepted values, llama.cpp flag equivalent, the mmap requirement of `lazy_mode = on`, and the `shards` / split-part rule. Add the Qwen4 engram example from the proposal. Verify the example parses with a test that loads it through `LlamaCppConfig`: `PROVIDER -E 'test(/documented_load_options_example_parses/)'`.

  - Note 3.x: `LlamaCppConfig::from_json` (used by the factory) does the `shards` + `ple` check on the raw map; `validate_load_options` runs first in `resolve_lora_paths`. Enum and `override_tensor` errors come from custom serde code so they name the key. Tests: `PROVIDER -E 'test(/load_mode|lazy_mode|override_entr|override_omitted|ple_alias|moe_cache_unset|draft_mtp_spelling|load_option_checks|shards_and_ple/)'` 13 passed; the four 3.2 provider tests 4 passed; `documented_load_options_example_parses` passed.

## 4. Model loading (`qmt-llama-cpp` `provider.rs`)

- [x] 4.1 Apply `load_mode`, `lazy_mode` and `override_tensor` in `target_model_params` (and to the fit's params, see group 6). Apply only `load_mode` to the MTP sidecar. Validate buffer type names against `llama_cpp_2::buffer_types()` and patterns through `add_buft_override`, after backend init and before loading. Covers:
  - `llama-cpp-model-loading / Load mode mmap is applied`;
  - `llama-cpp-model-loading / Lazy mode on is applied`;
  - `llama-cpp-model-loading / Override places matching tensors in the CPU buffer` (params carry the override);
  - `llama-cpp-model-loading / Unknown buffer type rejected with available names`;
  - `llama-cpp-model-loading / Invalid override pattern rejected before loading`;
  - `llama-cpp-model-loading / First matching override wins` (configured order is kept in the params; llama.cpp applies first-match);
  - `llama-cpp-model-loading / Load mode unset keeps the llama.cpp default`;
  - `llama-cpp-model-loading / Lazy mode unset keeps the llama.cpp default` (params side).

  Verify with `PROVIDER -E 'test(/load_mode_mmap_is_applied|lazy_mode_on_is_applied|override_places_matching_tensors|unknown_buffer_type_rejected|invalid_override_pattern_rejected|first_matching_override_wins|keeps_the_llama_cpp_default/)'`. Add a live test (ignored) that loads `QMT_LLAMA_TEST_MODEL` with `override_tensor = ["token_embd=CPU"]` and succeeds.
- [x] 4.2 Resolve `shards` with `parse_file_ref` next to `resolve_lora_paths`, before `model` is downloaded. Local paths must exist; HF files are fetched with `download_hf_file_sync`. With non-empty `shards`, fetch only the first part of `model` (task 2.3) and map a local later part to its first part. Covers:
  - `llama-cpp-model-loading / Engram shard from Hugging Face is accepted` (no tag request: unit test with the resolver seam);
  - `llama-cpp-model-loading / Missing local shard rejected before download`;
  - `llama-cpp-model-loading / Shard repo without path rejected`.

  Verify with `PROVIDER -E 'test(/engram_shard_from_hugging_face_is_accepted|missing_local_shard_rejected_before_download|shard_repo_without_path_rejected/)'`.
- [x] 4.3 Load with `LlamaModel::load_from_splits([first part, shards…])` when `shard_paths` is non-empty, else `load_from_file`. Map a llama.cpp load failure with shards to an error naming `model` and `shards`. Covers:
  - `llama-cpp-model-loading / Engram shard replaces the last split part`;
  - `llama-cpp-model-loading / Mismatched shards fail the load`;
  - `llama-cpp-model-loading / Empty shards load as before`.

  Verify the path selection with a unit test on the loader decision: `PROVIDER -E 'test(/engram_shard_replaces_the_last_split_part|empty_shards_load_as_before/)'`. Verify the failure message with a unit test that feeds a load error through the error mapping: `PROVIDER -E 'test(/mismatched_shards_fail_the_load/)'`. Add live tests (ignored) that:
  - load `QMT_LLAMA_TEST_SPLIT_MODEL` part 1 + part 2 given as `shards`, and succeed;
  - load part 1 + an unrelated GGUF as a shard, and fail with the named error while the process keeps running.
- [x] 4.4 Extend `ModelCacheKey` and `cache_key` with `load_mode`, `lazy_mode`, the parsed `override_tensor` list and the resolved `shard_paths`. Covers:
  - `llama-cpp-model-loading / Different override list reloads the model`;
  - `llama-cpp-model-loading / Same load options reuse the loaded model`;
  - `llama-cpp-model-loading / Different shard reloads the model`.

  Verify with `PROVIDER -E 'test(/different_override_list_reloads_the_model|same_load_options_reuse_the_loaded_model|different_shard_reloads_the_model/)'`, following `cache_key_distinguishes_placement`.
- [x] 4.5 Run `cargo fmt -p qmt-llama-cpp -- --check` and `cargo clippy -p qmt-llama-cpp --no-default-features --features native --all-targets -- -D warnings`. Verify both pass.

  - Note 4.x: `LoadOptions` (load mode, lazy mode, parsed overrides) sits in `ModelCacheKey.load`, next to `shard_paths`; `ModelCacheKey::load_files()` is the loader decision; `target_load_error` is the error mapping; `resolve_shard_paths` / `resolve_target_path` take fetch seams. Focused runs: 4.1 8 passed, 4.2 3 passed, 4.3 3 passed, 4.4 3 passed. 4.5: `cargo fmt -p qmt-llama-cpp -- --check` and `cargo clippy -p qmt-llama-cpp --no-default-features --features native --all-targets -- -D warnings` pass.
  - Live (env `QMT_RUN_LIVE_LLAMA_LOAD=1`, models from the local Hugging Face cache; machine: Apple Silicon, Metal, 48 GB): `override_tensor_token_embd_to_cpu_loads_live` (gemma-3-270m) passed; `split_parts_given_as_shards_load_live` (Qwen4-35B-A3B UD-Q5_K_M part 1 + part 2) passed in 72 s; `unrelated_shard_fails_the_load_and_the_process_keeps_running_live` (part 1 + gemma as a shard) passed with the named error, and a later load worked.

## 5. MoE expert cache (`qmt-llama-cpp` `context.rs`, `mtp.rs`)

- [x] 5.1 Add the MoE fields to `ContextSettings` and apply them in `ContextSettings::apply` for target contexts (MiB → bytes). Add `ContextSettings::mtp_draft_params()`, which builds the MTP draft context params with MoE cache 0. Use it in `mtp.rs`, and in group 6's fit. Covers:
  - `llama-cpp-model-loading / MoE cache unset is disabled`;
  - `llama-cpp-model-loading / MoE cache size is applied in bytes`;
  - `llama-cpp-model-loading / MTP draft context has no MoE cache`.

  Verify with `PROVIDER -E 'test(/moe_cache_unset_is_disabled|moe_cache_size_is_applied_in_bytes|mtp_draft_context_has_no_moe_cache/)'`, asserting the `LlamaContextParams` getters added in 1.6.
- [x] 5.2 Document `moe_cache_mib` / `moe_cache_cpu_share` (target-only, experimental upstream, meaningful when experts stay in host memory) in `docs/docs/core/available-providers.md`. Verify the docs table lists both keys with defaults.

  - Note 5.x: `ContextSettings` carries `moe_cache_mib` and the share as `f32` bits (keeps `Eq` for the cache key); `mtp_draft_params(n_ctx, n_batch)` is used by `mtp.rs` and by the fit. `PROVIDER` filter for 5.1: 4 passed. 5.2 and the docs rows are in `available-providers.md` ("Load options" section and the table).

## 6. Fit with MTP, overrides and shards (`qmt-llama-cpp` `provider.rs`)

- [x] 6.1 Change `fit_skip_reason` so that only a sidecar (`speculative.model`) skips the fit, with the reason text "a speculative sidecar model is configured". Covers:
  - `model-context-window / Bundled MTP model is fitted`;
  - `model-context-window / Sidecar MTP model skips the fit`;
  - `model-context-window / Unconfigured model is fitted`, `model-context-window / Configured n_ctx is kept by the fit` and `model-context-window / Fit can be turned off` (existing tests still pass).

  Verify with `PROVIDER -E 'test(/bundled_mtp_model_is_fitted|sidecar_mtp_model_skips_the_fit|unconfigured_model_is_fitted|configured_n_ctx_is_kept_by_the_fit|fit_can_be_turned_off|warns_when_the_fit_is_skipped/)'`. Update `warns_when_the_fit_is_skipped` for the new reason.
- [x] 6.2 In `fit_target_params`:
  - pass every path (first part + shards);
  - pass the MTP extra (`ContextSettings::mtp_draft_params()`, `shares_model = true`) when bundled MTP is configured;
  - pass params that already carry `load_mode`, `lazy_mode` and the configured overrides.

  On `FitError::Failure` with overrides configured, log the warning naming tensor overrides and load the unfitted params, overrides included. Covers:
  - `model-context-window / Fit with an override picks a context size`;
  - `model-context-window / Fit that would move layers keeps the overrides`;
  - `model-context-window / Fit measures configured shards`;
  - `model-context-window / Fitted context leaves room for the MTP context`.

  Verify the arguments with a unit test on the fit-input builder (paths, extra, preset overrides): `PROVIDER -E 'test(/fit_measures_configured_shards|fit_with_an_override_picks_a_context_size|fit_that_would_move_layers_keeps_the_overrides/)'`. The warning text is asserted by feeding `FitError::Failure` through the branch. Add live tests (ignored):
  - `fitted_context_leaves_room_for_the_mtp_context` fits `QMT_LLAMA_TEST_MTP_MODEL` with and without `speculative` and asserts `n_ctx(with) <= n_ctx(without)`;
  - a fit with `override_tensor = ["token_embd=CPU"]` on `QMT_LLAMA_TEST_MODEL` returns a context size with the override still present.
- [x] 6.3 Update the `n_ctx` and `fit` rows and the speculative section of `docs/docs/core/available-providers.md`: bundled MTP now fits, a sidecar still skips, and the fit keeps tensor overrides. Add a `CHANGELOG.md` `## Unreleased` entry under "Changed" for the MTP fit behaviour (with `fit = false` to restore it), and under "Added" for the new llama.cpp options. Verify both files mention `speculative`, `fit = false` and the new keys.
- [x] 6.4 Run `cargo fmt -p qmt-llama-cpp -- --check` and `cargo clippy -p qmt-llama-cpp --no-default-features --features native --all-targets -- -D warnings`. Verify both pass.

  - Note 6.x: `fit_inputs`, `settle_fit` and `fit_failure_warning` are the unit-test seams. 6.1 filter: 6 passed; 6.2 filter: 4 passed. Live: `fitted_context_leaves_room_for_the_mtp_context_live` passed on Qwen4-35B-A3B UD-Q5_K_M (bundled MTP) and `fit_keeps_the_token_embd_override_live` passed on gemma-3-270m. `docs/docs/core/available-providers.md` and `CHANGELOG.md` updated (Changed: BREAKING MTP fit, `fit = false` restores; Added: the new keys). 6.4: fmt and clippy pass as in 4.5.

## 7. Integration checks

- [x] 7.1 Run the full provider suite once: `PROVIDER`. Verify it passes with the live tests skipped.
- [x] 7.2 Run the live checks on a machine with the test models: `QMT_RUN_LIVE_LLAMA_LOAD=1 PROVIDER --run-ignored only -E 'test(/live/)'`, and `FORK --run-ignored only`. Verify all pass. Manually run the Qwen4 engram config from the docs and verify it loads and generates. Record the device and result in the PR.
- [x] 7.3 Check the downstream users of `querymt-provider-common` build: `cargo check -p qmt-mrs --no-default-features --features native`, `cargo t-runtime --no-run` and `cargo check -p querymt-cli`. Verify each succeeds.
- [x] 7.4 Run `openspec validate add-llama-cpp-load-options --strict` and verify it reports the change as valid.

  - Note 7.1: `cargo nextest run -p qmt-llama-cpp --no-default-features --features native`: 276 passed, 16 skipped (live); doctests 2 passed.
  - Note 7.2 (done; Apple M4 Pro, Metal, 48 GB):
    - Provider: `QMT_RUN_LIVE_LLAMA_LOAD=1 PROVIDER --run-ignored only -E 'test(/provider::live_tests/)'`: 5 passed, none skipped. The split test needs `QMT_LLAMA_TEST_SPLIT_MODEL_PART2` as well, or it skips silently. The 8 `lora::live_tests` match `/live/` but belong to `QMT_RUN_LIVE_LLAMA_LORA` and were not run.
    - Fork: `FORK --features common,mtmd --run-ignored only -j1`: 35 passed (`mtmd` is needed for the vision/mmproj tests). Models: `LLAMA_TEST_MODEL` gemma-3-270m; `LLAMA_TEST_EMBED_MODEL` bge-small-en-v1.5-f16; `LLAMA_TEST_VISION_MODEL` + `LLAMA_TEST_MMPROJ` Qwen3-VL-8B-Instruct UD-Q6_K_XL + mmproj-F16; split model Qwen4-35B-A3B UD-Q5_K_M parts 1+2; `LLAMA_TEST_MTP_MODEL` Qwen3.5-0.8B-Q4_0 (`unsloth/Qwen3.5-0.8B-MTP-GGUF`). `speculative::tests::prompt_batch_processed` aborts (SIGABRT in `llm_graph_input_rs::set_input_rep`) with the Qwen4 file as `LLAMA_TEST_MTP_MODEL` and passes with the small MTP model it was written for; `fit_params_live_mtp_extra_model` passes with either.
    - Manual engram run (temporary example, removed afterwards): docs config with `UD-Q5_K_M` instead of `UD-Q4_K_XL` (the latter is not cached) and the real `engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file` as an `hf:` shard, with `draft-mtp` `n_max = 2`, `override_tensor = ["per_layer_token_embd=CPU"]`, `load_mode = "mmap"`, `lazy_mode = "on"`, `moe_cache_mib = 4096`. It fitted (`n_ctx=321280`, 1 override), loaded through `load_from_splits` and generated text ("Hello! I hope your day is going well.", stop: Stop). Without `speculative` it also generated.
    - Bug found and fixed on the way: `mtp.rs::validate_models` compared the draft's `n_embd_out` with the target's `n_embd`. Qwen4 has `n_embd_out = 4 * n_embd` (8192 vs 2048), so `draft-mtp` was rejected for it, with or without the new options, and the same with a sidecar. It now compares `n_embd_out` on both sides, as `common/speculative.cpp` does. After the fix: `cargo fmt` and `cargo clippy -p qmt-llama-cpp ... -D warnings` pass, and `PROVIDER` is 276 passed / 16 skipped.
  - Note 7.3: `cargo check -p qmt-mrs --no-default-features --features native`, `cargo t-runtime --no-run` and `cargo check -p querymt-cli` all succeed (existing warnings only). 7.4: `openspec validate add-llama-cpp-load-options --strict` reports the change valid.

## Workflow follow-up

- Optionally open a PR upstream (`utilityai/llama-cpp-rs`) with the generic fork additions (1.2–1.6) once they have settled.
- Archive the change after review.
