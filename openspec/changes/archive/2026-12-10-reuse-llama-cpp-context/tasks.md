# Tasks

Scenarios are in `specs/llama-cpp-context-reuse/spec.md` and are cited below as `reuse / <Scenario name>`. Unless a task says otherwise, tests run with:

```
cargo nextest run -p qmt-llama-cpp --no-default-features --features native -E 'test(/<name>/)'
```

The usage-line tests and the ATIF test of task 5.2 are in other packages:

```
cargo nextest run -p querymt-cli -E 'test(/usage_line_/)'
cargo nextest run -p querymt-agent-services -E 'test(/prompt_tokens_include_cache_read_and_cached_tokens_report_it/)'
```

Groups 1 to 5 are step 1 (requests without speculative decoding) and are complete on their own. Groups 6 and 7 are step 2 (speculative decoding).

## 1. Fork additions for step 1 (`llama-cpp-rs`)

- [x] 1.1 Add `LlamaModel::n_swa` over `llama_model_n_swa` in `llama-cpp-2/src/model.rs`; verify `cargo check -p llama-cpp-2 --features common` in the fork.
- [x] 1.2 Add a wrapper of `common_context_can_seq_rm` (shim in `llama-cpp-sys-2/wrapper_common.h` and `.cpp`, safe method on `LlamaContext` returning an enum: none, partial, whole sequences only, bounded) behind the `common` feature; verify `cargo check -p llama-cpp-2 --features common` and, with a local `qwen35` GGUF, record what the fork's ignored live test reports (expected: "whole sequences only"; any other answer is noted in `design.md` D5 before group 3 starts).
  - Live result (user's manual run): the fork test `can_seq_rm_reports_the_model_memory_kind` printed `can_seq_rm = WholeSequencesOnly, is_hybrid = true, is_recurrent = false, n_swa = 0` on a `qwen35` model. This is the expected answer; recorded in `design.md` D5.
- [x] 1.3 Push the fork branch, move the `llama-cpp-2` revision in `Cargo.lock` (and the branch in `crates/providers/llama-cpp/Cargo.toml` if it changed); verify `cargo check -p qmt-llama-cpp --no-default-features --features native`.

## 2. Options

- [x] 2.1 Add `cache_prompt` (default `true`) and `ctx_checkpoints` (default `32`) to `LlamaCppConfig` with schema entries, and leave `crates/recipes/src/allowed.rs` unchanged. Covers `reuse / Prompt cache value is not a boolean`, `reuse / Checkpoint limit default` (the default value) and `reuse / Checkpoint limit is not a non-negative integer`; verify tests `prompt_cache_value_is_not_a_boolean`, `checkpoint_limit_default`, `checkpoint_limit_is_not_a_non_negative_integer`, a test that `cache_prompt = false` and `ctx_checkpoints = 0` parse, and that `recipe_allowed_options_parse_as_provider_config` still passes.
- [x] 2.2 Document both options, their defaults and the memory held between requests in `docs/docs/core/available-providers.md`; verify the docs build passes (`uvx --from zensical zensical build -f docs/mkdocs.yml`, the toolchain of `docs/requirements.txt`; `mkdocs build -f docs/mkdocs.yml` where `mkdocs` is installed) and the documented example parses in a test `documented_prompt_cache_example_parses`.

## 3. Reuse decisions without a model

- [x] 3.1 Add the context-operations trait of design D2 and its test fake (token list, recorded calls, a "cannot rewind" mode, a failing-decode mode); verify the fake's own tests `fake_context_*` pass. Names no scenario.
- [x] 3.2 Port the common prefix and `server_prompt::get_reuse` as `plan_reuse`, and write the preparation steps of design D1 for contexts that can be rewound. Covers `reuse / First request on a model`, `reuse / Prompt that shares nothing`, `reuse / Same prompt sent twice`, `reuse / History edited before the end`, `reuse / Shorter prompt than the kept one` and `reuse / Next step of a conversation`; verify tests `first_request_on_a_model`, `prompt_that_shares_nothing`, `same_prompt_sent_twice`, `history_edited_before_the_end`, `shorter_prompt_than_the_kept_one` and `next_step_of_a_conversation`, each asserting the fake's token list and the decoded range.
- [x] 3.3 Take checkpoints while a prompt is decoded (`4 + n_ubatch` and 4 tokens before its end) and port the bookkeeping of `create_checkpoint` with the 8,192-token minimum step. Covers `reuse / Hybrid model continues a conversation`, `reuse / Model that can be rewound takes no checkpoint`, `reuse / Limit reached during a long conversation`, `reuse / Checkpoint limit of zero` and `reuse / Checkpoint limit default` (the count kept); verify tests `hybrid_model_continues_a_conversation`, `model_that_can_be_rewound_takes_no_checkpoint`, `limit_reached_during_a_long_conversation`, `checkpoint_limit_of_zero` and `checkpoint_limit_default_keeps_32`.
- [x] 3.4 Restore from a checkpoint, drop checkpoints that cover unshared tokens, and fall back to the whole prompt. Covers `reuse / Hybrid model with no usable checkpoint`, `reuse / Hybrid model without checkpoints` and `reuse / Checkpoint past an edit is dropped`; verify tests `hybrid_model_with_no_usable_checkpoint`, `hybrid_model_without_checkpoints` and `checkpoint_past_an_edit_is_dropped`, and that `next_step_of_a_conversation` also passes with the fake in "cannot rewind" mode.
- [x] 3.5 Return the reused and processed counts, check the consumer before each prompt batch, and drop the kept state on a decode error. Covers `reuse / Usage of a request that reused`, `reuse / Usage of a request that reused nothing`, `reuse / Stream dropped during prompt processing` and `reuse / Request fails while processing`; verify tests `usage_of_a_request_that_reused`, `usage_of_a_request_that_reused_nothing`, `stream_dropped_during_prompt_processing` and `request_fails_while_processing`.

## 4. The kept context and its worker

- [x] 4.1 Add the worker thread of design D3 to `CachedModel`, generic over the kept slot so tests use the fake, with the context dropped before the model. Covers `reuse / Another model is loaded`, `reuse / Idle time` and `reuse / Provider built again for the same model`; verify tests `another_model_is_loaded` (drop order recorded by the fake), `idle_time` (the same slot serves two jobs and the worker has no timer) and `provider_built_again_for_the_same_model`.
- [x] 4.2 Identify a kept context by the options of design D7. Covers `reuse / KV cache type changed between requests`, `reuse / Adapter scale changed between requests`, `reuse / Sampling options changed between requests`, `reuse / Unsized context large enough for the request` and `reuse / Unsized context too small for the request`; verify tests `kv_cache_type_changed_between_requests`, `adapter_scale_changed_between_requests`, `sampling_options_changed_between_requests`, `unsized_context_large_enough_for_the_request` and `unsized_context_too_small_for_the_request`.
- [x] 4.3 Let a request that finds the worker busy on an unfitted model run on its own thread without the slot. Covers `reuse / Request while the kept context is busy on an unfitted model`; verify test `request_while_the_kept_context_is_busy_on_an_unfitted_model`, which holds the worker with a blocked job and asserts the slot is unchanged.
- [x] 4.4 Release the kept context before a request that cannot reuse runs (design D8): media, `backend_sampling`, `cache_prompt = false`, and for now speculative decoding. Covers `reuse / Request with an image`, `reuse / Request with backend sampling` and `reuse / Prompt cache turned off`; verify tests `request_with_an_image`, `request_with_backend_sampling`, `prompt_cache_turned_off` and `speculative_request_runs_without_the_kept_context` (the last one is removed in 7.1), each asserting the release is recorded before the request's context is created.

## 5. Generation uses the kept context (step 1)

- [x] 5.1 Route the text paths of `generate`, `generate_streaming_with_thinking` and `prefill_for_tool_generation` through the worker and the preparation path, append each generated token to the kept tokens, report `cache_read` and `input_tokens` in every response, and update the call-site count test in `src/lora.rs`. Covers `reuse / Prompt cache is on by default`, `reuse / Stream dropped during generation` and `reuse / Two conversations share a system prompt`; verify tests `prompt_cache_is_on_by_default`, `stream_dropped_during_generation` and `two_conversations_share_a_system_prompt` on the fake, and that the existing package tests pass with the full command and no filter.
- [x] 5.2 Confirm that context-size and compaction inputs in `querymt-agent-runtime` and the usage line of `querymt-cli` use `input_tokens + cache_read`; verify by reading each consumer found with `rg -n 'input_tokens' crates/agent-runtime/src crates/agent-services/src crates/cli/src` and record the list in the pull request. A consumer that reads `input_tokens` alone is reported before the step is called done.
  - Consumers read, and the result (production code only; tests and fixtures excluded):
    - `crates/agent-runtime/src/middleware/state.rs:72` (`total_input_tokens`, a running sum of processed tokens) and `:86` (context size: `input + output + reasoning + cache_read + cache_write`): fine.
    - `crates/agent-runtime/src/middleware/output_limit.rs:140` (`input_tokens + cache_read + cache_write`): fine.
    - `crates/agent-services/src/accounting/reducer.rs:35`: fine. Accounting keeps `input` and `cache_read` as separate priced buckets.
    - `crates/agent-runtime/src/acp/shared.rs:1992-2013`: fine. It carries `cache_read` beside `input_tokens`.
    - `crates/agent-runtime/src/agent/utils.rs:665-679` and `crates/agent-runtime/src/delegation/summarizer.rs:952-964,1086`: fine. The OTel attributes `gen_ai.usage.input_tokens` and `gen_ai.usage.cache_read.input_tokens` are reported separately.
    - `crates/agent-runtime/src/agent/execution/transitions.rs:1515`: a `trace!` line only. No change.
    - `crates/cli/src/chat.rs` usage log line: read `input_tokens` alone. **Fixed**: it logs `input_tokens + cache_read` as the input and adds `(N cached)` when `cache_read > 0` (`format_usage_line`; tests `usage_line_counts_reused_prompt_tokens`, `usage_line_without_reuse_shows_the_processed_count`).
    - `crates/agent-services/src/export/atif.rs` `add_agent_step_from_turn`: read `input_tokens` alone as `prompt_tokens` and left `cached_tokens` empty. **Fixed**: `prompt_tokens = input_tokens + cache_read`, `cached_tokens = Some(cache_read)`, and `total_cached_tokens` now sums `cache_read` (it was always 0). ATIF's `prompt_tokens` is the whole prompt and `cached_tokens` the cached part of it. Test `prompt_tokens_include_cache_read_and_cached_tokens_report_it`.
  - Both fixes are a user decision, see DEV-10.
- [x] 5.3 Add ignored live tests (in `src/live_tests.rs`, because they read the checkpoints from the worker's slot) that run only with `QMT_RUN_LIVE_LLAMA_REUSE=1` and a local GGUF in `QMT_LLAMA_REUSE_MODEL` (a `qwen35` model, so checkpoints are used): a two-request conversation, a repeat with `cache_prompt = false`, and a greedy comparison of the first 64 tokens with and without the cache that prints the size of one checkpoint. Covers `reuse / Next step of a conversation`, `reuse / Hybrid model continues a conversation`, `reuse / Prompt cache turned off` and `reuse / Usage of a request that reused` on a real context; verify with `--run-ignored only -E 'test(/live_reuse/)'` and record the output, the checkpoint size and any difference between the two greedy runs in the pull request.
  - Live result (user's manual run): `live_reuse_two_request_conversation`, `live_reuse_prompt_cache_turned_off` and `live_reuse_greedy_reply_matches_without_the_cache` passed on `Qwen3.5-0.8B-Q5_K_M` and on `Qwen3.5-9B-Q5_K_M`.
  - **Missing recording:** the user did not capture the checkpoint size or the greedy-comparison line for these text-path runs, so the recording this task requires of them is incomplete. The user may rerun the tests to capture both. See DEV-11 and the first Open Question in `design.md`.
- [x] 5.4 Check a three-step agent turn by hand with `qmtcode` on the `mimo9b-single-vision` recipe; verify with the `llm_request_end` query on the session database that steps 2 and 3 report `cache_read > 0`, and record the seconds per step in the pull request.
  - Live result (2026-12-10, commit `024f47381`, debug `libqmt_llama_cpp.dylib`, Apple silicon with 48 GB, isolated `qmtcode --acp-ws` driven by `qmacp`): the turn read `a.txt`, read `b.txt`, wrote `c.txt` and ended with `endTurn`. `llm_request_end` per step (`input_tokens` / `cache_read` / output, seconds from `llm_request_start` to `llm_request_end`):
    - Step 1: 6455 / 0 / 74, 27 s (includes loading the model and projector).
    - Step 2: 97 / 6451 / 138, 7 s.
    - Step 3: 149 / 6544 / 76, 4 s.
    - Step 4 (final reply): 291 / 6689 / 1, 1 s.
- [x] 5.5 Add the "Unreleased" entry to `CHANGELOG.md` with both **BREAKING** notes (usage fields, memory held between requests) and the limits of step 1 (no speculative decoding, no media); verify the entry names `cache_prompt` and `ctx_checkpoints`.
- [x] 5.6 Run the package checks in order: `cargo check -p qmt-llama-cpp --no-default-features --features native`, the full nextest command without a filter, `cargo fmt -p qmt-llama-cpp -- --check`, `cargo clippy -p qmt-llama-cpp --all-targets --no-default-features --features native -- -D warnings`; verify all four pass.

## 6. Fork additions for step 2 (`llama-cpp-rs`)

- [x] 6.1 On the `qwen38-27b-swift15-iq3s-mtp` model, check that `MtpSpeculative::begin` starts a second request on the same object and what `common_speculative_get_state` returns for MTP; verify by recording both findings in `design.md` D11, and update D11 if the fallback it names is needed.
  - The second `begin` on the same `MtpSpeculative` works (it is part of the passing test of 6.2), so D11's primary form holds and the take-back fallback is not needed.
  - Live result (2026-12-10, fork `feat/load-options` at `090e7e15`, the revision in `Cargo.lock`; `cargo test -p llama-cpp-2 --no-default-features --features common,metal --lib -- --ignored --nocapture` with `LLAMA_TEST_MTP_MODEL` set to `Swift-1.5-Qwen3.8-27B-GSQ-RCO-IQ3_S-mtp.gguf`): `state_round_trips_and_begin_restarts` and `prompt_batch_processed` passed; the test printed `speculative state: Some(20480) bytes`. For MTP, `common_speculative_get_state` always returns one row of the head's carried hidden state, `n_embd` floats (5120 × 4 bytes on this model). See D11 and DEV-9.
- [x] 6.2 Add `MtpSpeculative::state` and `set_state` over `common_speculative_get_state` and `common_speculative_set_state` (and the way to take the contexts back out, only if 6.1 calls for it); verify `cargo check -p llama-cpp-2 --features common` and the fork's ignored MTP test with `LLAMA_TEST_MTP_MODEL`.
  - Live result (user's manual run): the fork test `state_round_trips_and_begin_restarts` passed with an MTP model.
- [x] 6.3 Move the `llama-cpp-2` revision in `Cargo.lock`; verify `cargo check -p qmt-llama-cpp --no-default-features --features native`.

## 7. Speculative decoding uses the kept context (step 2)

- [x] 7.1 Keep the `MtpSpeculative` pair in the slot, add the speculative settings to the context identity, and remove the bypass and its test from 4.4. Covers `reuse / Speculative request continues a conversation` and `reuse / Switching speculative decoding on or off`; verify tests `speculative_request_continues_a_conversation` and `switching_speculative_decoding_on_or_off` on a fake pair.
- [x] 7.2 Store the draft's partial state and the speculative state in every checkpoint, restore all three together, and clear both contexts when the draft cannot be restored. Covers `reuse / Draft state cannot be restored`; verify test `draft_state_cannot_be_restored`, and that `hybrid_model_continues_a_conversation` passes for the pair.
- [x] 7.3 Cut both contexts back to the last committed position at the end of a run and keep only committed tokens. Covers `reuse / Rejected drafts are not kept`; verify test `rejected_drafts_are_not_kept`.
- [x] 7.4 Add an ignored live test (in `src/live_tests.rs`, beside those of 5.3) gated by `QMT_RUN_LIVE_LLAMA_REUSE=1` and `QMT_LLAMA_REUSE_MTP_MODEL`: a two-request speculative conversation and a greedy comparison with and without the cache. Covers `reuse / Speculative request continues a conversation` on real contexts; verify with `--run-ignored only -E 'test(/live_reuse_speculative/)'` and record the output in the pull request.
  - Live result (user's manual run, MTP model): `live_reuse_speculative_conversation` and `live_reuse_speculative_greedy_reply_matches_without_the_cache` passed.
    - First request: `input_tokens: 981, cache_read: 0`.
    - Second request: `input_tokens: 26, cache_read: 977`.
    - The kept pair held 1035 tokens.
    - Three pair checkpoints, at 465, 977 and 999 tokens, each 171,145,512 bytes (target, draft and speculative state together).
    - The greedy comparison reported identical replies, but over only 4 characters. That is a weak comparison.
- [x] 7.5 Check a three-step agent turn by hand with `qmtcode` on the `qwen38-27b-swift15-iq3s-mtp` recipe; verify with the session database query that steps 2 and 3 report `cache_read > 0`, and record the seconds per step next to the 129 s, 115 s and 147 s measured before the change.
  - Live result (same setup as 5.4, freshly started server, base recipe with MTP speculative decoding): the same three-step turn ended with `endTurn`. Per step (`input_tokens` / `cache_read` / output, seconds; before the change in brackets):
    - Step 1: 6673 / 0 / 26, 98 s [129 s]. Includes loading (llama.cpp reports 51.5 s for the target and 6.9 s for the draft).
    - Step 2: 275 / 6669 / 26, 10 s [115 s].
    - Step 3: 189 / 6940 / 57, 14 s [147 s].
    - Step 4 (final reply): 263 / 7125 / 2, 11 s.
  - The draft acceptance rate was not recorded.
- [x] 7.6 Update the `CHANGELOG.md` entry and `docs/docs/core/available-providers.md` to say speculative decoding reuses too, then run the four package checks of 5.6; verify they pass and the docs build of 2.2 passes.

## 8. Integration

- [x] 8.1 Confirm no workspace package depends on `qmt-llama-cpp` with `cargo tree -i qmt-llama-cpp --workspace --depth 1`, and run `cargo nextest run -p querymt-recipes` because it is a dev-dependency of the provider's tests; verify both.
- [x] 8.2 Run `openspec validate reuse-llama-cpp-context --strict`; verify it passes and that every scenario of the spec is named by a task above.

## Workflow follow-up

- Step 1 may be merged and released on its own after group 5; groups 6 and 7 follow in the same change.
- Archive the change after the project's review requirements are satisfied, then verify the archived spec.
