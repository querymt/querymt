# Tasks

Scenarios are in `specs/llama-cpp-context-reuse/spec.md` and are cited below as `reuse / <Scenario name>`. Unless a task says otherwise, tests run with:

```
cargo nextest run -p qmt-llama-cpp --no-default-features --features native -E 'test(/<name>/)'
```

Groups 1 to 5 are step 1 (requests without speculative decoding) and are complete on their own. Groups 6 and 7 are step 2 (speculative decoding).

## 1. Fork additions for step 1 (`llama-cpp-rs`)

- [ ] 1.1 Add `LlamaModel::n_swa` over `llama_model_n_swa` in `llama-cpp-2/src/model.rs`; verify `cargo check -p llama-cpp-2 --features common` in the fork.
- [ ] 1.2 Add a wrapper of `common_context_can_seq_rm` (shim in `llama-cpp-sys-2/wrapper_common.h` and `.cpp`, safe method on `LlamaContext` returning an enum: none, partial, whole sequences only, bounded) behind the `common` feature; verify `cargo check -p llama-cpp-2 --features common` and, with a local `qwen35` GGUF, record what the fork's ignored live test reports (expected: "whole sequences only"; any other answer is noted in `design.md` D5 before group 3 starts).
- [ ] 1.3 Push the fork branch, move the `llama-cpp-2` revision in `Cargo.lock` (and the branch in `crates/providers/llama-cpp/Cargo.toml` if it changed); verify `cargo check -p qmt-llama-cpp --no-default-features --features native`.

## 2. Options

- [ ] 2.1 Add `cache_prompt` (default `true`) and `ctx_checkpoints` (default `32`) to `LlamaCppConfig` with schema entries, and leave `crates/recipes/src/allowed.rs` unchanged. Covers `reuse / Prompt cache value is not a boolean`, `reuse / Checkpoint limit default` (the default value) and `reuse / Checkpoint limit is not a non-negative integer`; verify tests `prompt_cache_value_is_not_a_boolean`, `checkpoint_limit_default`, `checkpoint_limit_is_not_a_non_negative_integer`, a test that `cache_prompt = false` and `ctx_checkpoints = 0` parse, and that `recipe_allowed_options_parse_as_provider_config` still passes.
- [ ] 2.2 Document both options, their defaults and the memory held between requests in `docs/docs/core/available-providers.md`; verify `mkdocs build -f docs/mkdocs.yml` passes and the documented example parses in a test `documented_prompt_cache_example_parses`.

## 3. Reuse decisions without a model

- [ ] 3.1 Add the context-operations trait of design D2 and its test fake (token list, recorded calls, a "cannot rewind" mode, a failing-decode mode); verify the fake's own tests `fake_context_*` pass. Names no scenario.
- [ ] 3.2 Port the common prefix and `server_prompt::get_reuse` as `plan_reuse`, and write the preparation steps of design D1 for contexts that can be rewound. Covers `reuse / First request on a model`, `reuse / Prompt that shares nothing`, `reuse / Same prompt sent twice`, `reuse / History edited before the end`, `reuse / Shorter prompt than the kept one` and `reuse / Next step of a conversation`; verify tests `first_request_on_a_model`, `prompt_that_shares_nothing`, `same_prompt_sent_twice`, `history_edited_before_the_end`, `shorter_prompt_than_the_kept_one` and `next_step_of_a_conversation`, each asserting the fake's token list and the decoded range.
- [ ] 3.3 Take checkpoints while a prompt is decoded (`4 + n_ubatch` and 4 tokens before its end) and port the bookkeeping of `create_checkpoint` with the 8,192-token minimum step. Covers `reuse / Hybrid model continues a conversation`, `reuse / Model that can be rewound takes no checkpoint`, `reuse / Limit reached during a long conversation`, `reuse / Checkpoint limit of zero` and `reuse / Checkpoint limit default` (the count kept); verify tests `hybrid_model_continues_a_conversation`, `model_that_can_be_rewound_takes_no_checkpoint`, `limit_reached_during_a_long_conversation`, `checkpoint_limit_of_zero` and `checkpoint_limit_default_keeps_32`.
- [ ] 3.4 Restore from a checkpoint, drop checkpoints that cover unshared tokens, and fall back to the whole prompt. Covers `reuse / Hybrid model with no usable checkpoint`, `reuse / Hybrid model without checkpoints` and `reuse / Checkpoint past an edit is dropped`; verify tests `hybrid_model_with_no_usable_checkpoint`, `hybrid_model_without_checkpoints` and `checkpoint_past_an_edit_is_dropped`, and that `next_step_of_a_conversation` also passes with the fake in "cannot rewind" mode.
- [ ] 3.5 Return the reused and processed counts, check the consumer before each prompt batch, and drop the kept state on a decode error. Covers `reuse / Usage of a request that reused`, `reuse / Usage of a request that reused nothing`, `reuse / Stream dropped during prompt processing` and `reuse / Request fails while processing`; verify tests `usage_of_a_request_that_reused`, `usage_of_a_request_that_reused_nothing`, `stream_dropped_during_prompt_processing` and `request_fails_while_processing`.

## 4. The kept context and its worker

- [ ] 4.1 Add the worker thread of design D3 to `CachedModel`, generic over the kept slot so tests use the fake, with the context dropped before the model. Covers `reuse / Another model is loaded`, `reuse / Idle time` and `reuse / Provider built again for the same model`; verify tests `another_model_is_loaded` (drop order recorded by the fake), `idle_time` (the same slot serves two jobs and the worker has no timer) and `provider_built_again_for_the_same_model`.
- [ ] 4.2 Identify a kept context by the options of design D7. Covers `reuse / KV cache type changed between requests`, `reuse / Adapter scale changed between requests`, `reuse / Sampling options changed between requests`, `reuse / Unsized context large enough for the request` and `reuse / Unsized context too small for the request`; verify tests `kv_cache_type_changed_between_requests`, `adapter_scale_changed_between_requests`, `sampling_options_changed_between_requests`, `unsized_context_large_enough_for_the_request` and `unsized_context_too_small_for_the_request`.
- [ ] 4.3 Let a request that finds the worker busy on an unfitted model run on its own thread without the slot. Covers `reuse / Request while the kept context is busy on an unfitted model`; verify test `request_while_the_kept_context_is_busy_on_an_unfitted_model`, which holds the worker with a blocked job and asserts the slot is unchanged.
- [ ] 4.4 Release the kept context before a request that cannot reuse runs (design D8): media, `backend_sampling`, `cache_prompt = false`, and for now speculative decoding. Covers `reuse / Request with an image`, `reuse / Request with backend sampling` and `reuse / Prompt cache turned off`; verify tests `request_with_an_image`, `request_with_backend_sampling`, `prompt_cache_turned_off` and `speculative_request_runs_without_the_kept_context` (the last one is removed in 7.1), each asserting the release is recorded before the request's context is created.

## 5. Generation uses the kept context (step 1)

- [ ] 5.1 Route the text paths of `generate`, `generate_streaming_with_thinking` and `prefill_for_tool_generation` through the worker and the preparation path, append each generated token to the kept tokens, report `cache_read` and `input_tokens` in every response, and update the call-site count test in `src/lora.rs`. Covers `reuse / Prompt cache is on by default`, `reuse / Stream dropped during generation` and `reuse / Two conversations share a system prompt`; verify tests `prompt_cache_is_on_by_default`, `stream_dropped_during_generation` and `two_conversations_share_a_system_prompt` on the fake, and that the existing package tests pass with the full command and no filter.
- [ ] 5.2 Confirm that context-size and compaction inputs in `querymt-agent-runtime` and the usage line of `querymt-cli` use `input_tokens + cache_read`; verify by reading each consumer found with `rg -n 'input_tokens' crates/agent-runtime/src crates/agent-services/src crates/cli/src` and record the list in the pull request. A consumer that reads `input_tokens` alone is reported before the step is called done.
- [ ] 5.3 Add ignored live tests that run only with `QMT_RUN_LIVE_LLAMA_REUSE=1` and a local GGUF in `QMT_LLAMA_REUSE_MODEL` (a `qwen35` model, so checkpoints are used): a two-request conversation, a repeat with `cache_prompt = false`, and a greedy comparison of the first 64 tokens with and without the cache that prints the size of one checkpoint. Covers `reuse / Next step of a conversation`, `reuse / Hybrid model continues a conversation`, `reuse / Prompt cache turned off` and `reuse / Usage of a request that reused` on a real context; verify with `--run-ignored only -E 'test(/live_reuse/)'` and record the output, the checkpoint size and any difference between the two greedy runs in the pull request.
- [ ] 5.4 Check a three-step agent turn by hand with `qmtcode` on the `mimo9b-single-vision` recipe; verify with the `llm_request_end` query on the session database that steps 2 and 3 report `cache_read > 0`, and record the seconds per step in the pull request.
- [ ] 5.5 Add the "Unreleased" entry to `CHANGELOG.md` with both **BREAKING** notes (usage fields, memory held between requests) and the limits of step 1 (no speculative decoding, no media); verify the entry names `cache_prompt` and `ctx_checkpoints`.
- [ ] 5.6 Run the package checks in order: `cargo check -p qmt-llama-cpp --no-default-features --features native`, the full nextest command without a filter, `cargo fmt -p qmt-llama-cpp -- --check`, `cargo clippy -p qmt-llama-cpp --all-targets --no-default-features --features native -- -D warnings`; verify all four pass.

## 6. Fork additions for step 2 (`llama-cpp-rs`)

- [ ] 6.1 On the `qwen38-27b-swift15-iq3s-mtp` model, check that `MtpSpeculative::begin` starts a second request on the same object and what `common_speculative_get_state` returns for MTP; verify by recording both findings in `design.md` D11, and update D11 if the fallback it names is needed.
- [ ] 6.2 Add `MtpSpeculative::state` and `set_state` over `common_speculative_get_state` and `common_speculative_set_state` (and the way to take the contexts back out, only if 6.1 calls for it); verify `cargo check -p llama-cpp-2 --features common` and the fork's ignored MTP test with `LLAMA_TEST_MTP_MODEL`.
- [ ] 6.3 Move the `llama-cpp-2` revision in `Cargo.lock`; verify `cargo check -p qmt-llama-cpp --no-default-features --features native`.

## 7. Speculative decoding uses the kept context (step 2)

- [ ] 7.1 Keep the `MtpSpeculative` pair in the slot, add the speculative settings to the context identity, and remove the bypass and its test from 4.4. Covers `reuse / Speculative request continues a conversation` and `reuse / Switching speculative decoding on or off`; verify tests `speculative_request_continues_a_conversation` and `switching_speculative_decoding_on_or_off` on a fake pair.
- [ ] 7.2 Store the draft's partial state and the speculative state in every checkpoint, restore all three together, and clear both contexts when the draft cannot be restored. Covers `reuse / Draft state cannot be restored`; verify test `draft_state_cannot_be_restored`, and that `hybrid_model_continues_a_conversation` passes for the pair.
- [ ] 7.3 Cut both contexts back to the last committed position at the end of a run and keep only committed tokens. Covers `reuse / Rejected drafts are not kept`; verify test `rejected_drafts_are_not_kept`.
- [ ] 7.4 Add an ignored live test gated by `QMT_RUN_LIVE_LLAMA_REUSE=1` and `QMT_LLAMA_REUSE_MTP_MODEL`: a two-request speculative conversation and a greedy comparison with and without the cache. Covers `reuse / Speculative request continues a conversation` on real contexts; verify with `--run-ignored only -E 'test(/live_reuse_speculative/)'` and record the output in the pull request.
- [ ] 7.5 Check a three-step agent turn by hand with `qmtcode` on the `qwen38-27b-swift15-iq3s-mtp` recipe; verify with the session database query that steps 2 and 3 report `cache_read > 0`, and record the seconds per step next to the 129 s, 115 s and 147 s measured before the change.
- [ ] 7.6 Update the `CHANGELOG.md` entry and `docs/docs/core/available-providers.md` to say speculative decoding reuses too, then run the four package checks of 5.6; verify they pass and `mkdocs build -f docs/mkdocs.yml` passes.

## 8. Integration

- [ ] 8.1 Confirm no workspace package depends on `qmt-llama-cpp` with `cargo tree -i qmt-llama-cpp --workspace --depth 1`, and run `cargo nextest run -p querymt-recipes` because it is a dev-dependency of the provider's tests; verify both.
- [ ] 8.2 Run `openspec validate reuse-llama-cpp-context --strict`; verify it passes and that every scenario of the spec is named by a task above.

## Workflow follow-up

- Step 1 may be merged and released on its own after group 5; groups 6 and 7 follow in the same change.
- Archive the change after the project's review requirements are satisfied, then verify the archived spec.
