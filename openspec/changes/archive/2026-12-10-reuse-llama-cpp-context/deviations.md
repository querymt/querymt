# Deviations

## DEV-1: docs build checked with zensical
- Ref: tasks.md 2.2 (`mkdocs build -f docs/mkdocs.yml`)
- Planned: verify with `mkdocs build -f docs/mkdocs.yml`.
- Implemented: `mkdocs` is not installed in the environment; the docs toolchain in `docs/requirements.txt` is `zensical`, so the check was `uvx --from zensical zensical build -f docs/mkdocs.yml`, which reported "No issues found".
- Why: the named binary is not available; zensical reads the same `mkdocs.yml`.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. `mkdocs` is not installed and `docs/requirements.txt` names zensical, which reads the same `mkdocs.yml`; tasks.md 2.2 and 7.6 now name the zensical build. Rerun by the reviewer: no issues found.

## DEV-2: the "n - 1" step follows the server, after the plan
- Ref: design.md D1 flowchart (steps B-E)
- Planned: the flowchart reduces `n` by one when it covers the whole prompt (step D) before `plan_reuse` (step E).
- Implemented: `reuse::prepare` follows the vendored server (`server-context.cpp` around `get_reuse` and `[TAG_PROMPT_LOGITS]`): `plan_reuse` runs on the shared prefix with `has_new_tokens`, then the position is reduced by one when it equals the prompt length. `has_new_tokens` is the input that makes `plan_reuse` choose correctly in that case (it is already in D2's signature).
- Why: D2 and the task say "port, do not redesign"; reducing first would make the sliding-window and recurrent thresholds differ from the server's.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Checked against the vendored `server-context.cpp`: `get_reuse` runs on the shared prefix with `has_new_tokens`, and `[TAG_PROMPT_LOGITS]` reduces `n_past` after the checkpoint erase loop. D1 already says "in the server's order"; its flowchart is corrected to that order.

## DEV-3: a refused removal or restore clears the context instead of aborting
- Ref: design.md D1 steps G-K; spec "Draft state cannot be restored"
- Planned: port of the server.
- Implemented: where the server calls `GGML_ABORT` (`common_context_seq_rm` failing, target checkpoint restore failing) `prepare` clears the context, the kept tokens and the checkpoints and processes the whole prompt.
- Why: a provider must not abort the process; the spec scenario for an unrestorable draft state asks for exactly this fallback.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The spec asks for the whole-prompt fallback ("Draft state cannot be restored", "Hybrid model with no usable checkpoint"); D1 now states the fallback where the server aborts.

## DEV-4: a request that cannot reuse runs on its own thread, not on the worker
- Ref: design.md D8; tasks 4.4
- Planned: requests with media, `backend_sampling`, `cache_prompt = false` and (for now) speculative decoding run their existing code on the worker after the kept context is dropped.
- Implemented: `Dispatcher::dispatch` (`provider.rs`) releases the kept context through a worker job (`release_kept`) and then runs the existing code on the calling request thread, with a context of its own. On a model that was not fitted and whose worker is busy the release is skipped and the kept context is left alone. `generate`, `generate_streaming_with_thinking` and `prefill_for_tool_generation` also release a slot they are given before they create their own context.
- Why: the media inputs (bitmaps, multimodal context) are borrowed and cannot be moved into a `'static` job; the release-before-create ordering the requirement asks for is kept (tests `request_with_an_image`, `request_with_backend_sampling`, `prompt_cache_turned_off`, `speculative_request_runs_without_the_kept_context` assert it on the slot).
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The requirement (release before the request's own context is created, never two contexts for one request) holds: `Dispatcher::release_kept` runs a release job on the worker first, and every caller holds the `GenerationGate` on a fitted model for the whole request, so no other request can create a kept context meanwhile. On an unfitted, busy worker the kept context belongs to the running request, as "Request while the kept context is busy on an unfitted model" asks. D8 now describes this.

## DEV-5: only failures after the context was touched release the kept context
- Ref: spec "Cancelled and failed requests leave a correct state"
- Planned: a request that fails while it processes or generates releases the kept context.
- Implemented: `release_after_failure` (`generation.rs`) releases it for every error except `LLMError::InvalidRequest` (validation, such as a prompt that does not fit, which happens before the context is touched). Decode failures during `prepare` release it in `Slot::prepare` itself.
- Why: a request refused before it touched the context should not cost the next request its reuse.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Kept tokens follow each decoded batch and token, so only a failed decode leaves an unknown state; those errors are `ProviderError` and release the slot. `InvalidRequest` is raised by validation before the context is touched (or by a failed creation, after which the slot is already empty). D10 now says so.

## DEV-6: checkpoint state type is generic
- Ref: design.md D2, D11
- Planned: a checkpoint holds `data_tgt`, `data_dft`, `data_spec` byte vectors.
- Implemented: `ContextOps::State` is an associated type; `LlamaContext` uses the fork's opaque `SeqState` (the safe wrapper, no `unsafe` in the provider), the fake uses bytes. The pair state for step 2 will be a struct of these.
- Why: `SeqState` cannot be built from raw bytes in safe code.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. D2 and D11 now say the checkpoint state is the trait's associated type (`SeqState` for the real context); the spec does not prescribe a byte format.

## DEV-7: the fork's ignored tests were not run
- Ref: tasks 1.2, 6.2
- Planned: record the ignored live test output.
- Implemented: both ignored tests are written and compile (`cargo check -p llama-cpp-2 --features common --tests` in the fork); they need local GGUF models and were not run, as instructed.
- Why: live and manual tasks are left to the user.
- Contradicts a requirement or design decision: no
- Status: resolved
- Ruling: accepted. The user left the live runs to themselves; tasks 1.2 and 6.2 stay unticked until the recordings exist, so tasks.md needs no change.
- Update: resolved. The user has since run both fork tests by hand: `can_seq_rm_reports_the_model_memory_kind` reported `WholeSequencesOnly` on a `qwen35` model and `state_round_trips_and_begin_restarts` passed on an MTP model. The results are recorded under tasks 1.2 and 6.2, which are now ticked.

## DEV-8: live tests are in-crate, and the speculative pair is a `ModelSlot` beside the target slot
- Ref: tasks.md 5.3, 7.4 (ignored live tests); design.md D3, D11
- Planned: ignored live tests that run a conversation and print the size of one checkpoint; the kept slot holds the `MtpSpeculative` pair.
- Implemented: (a) the live tests are in `crates/providers/llama-cpp/src/live_tests.rs` (`#[cfg(test)]`, named `live_reuse_*` and `live_reuse_speculative_*`), not in `tests/`, because the checkpoint size and the kept pair are read from the worker's slot, which the public API does not expose. (b) The worker's slot is `ModelSlot<LlamaContext, Pair<SpecPair>>` (`slot.rs`): a target-only `Slot` and a pair `Slot` side by side; asking for one (`text()`/`pair()`) releases the other, so there are never two contexts and switching speculative decoding on or off starts from an empty context. The pair is composed by `pair.rs` (`PairParts`, `Pair`, `PairState`, `finish_run`) over `ContextOps`, so `reuse::prepare` runs unchanged. (c) `run_mtp` takes the slot and a `cancelled` callback and uses `kept.tokens` as the committed prefix; at the end `finish_run` cuts both contexts back to `kept.tokens.len()` and drops the kept state when a context refuses the cut. (d) the backend guard is taken only while the pair is created, not for the whole run.
- Why: (a) needed access to internals; (b) keeps `reuse` generic and testable on a fake pair; (c) matches D11 "cut back to the last committed position"; (d) a kept pair must not hold the global backend lock between requests.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. (a) tasks.md 5.3 and 7.4 name no location; they now name `src/live_tests.rs`. (b) `ModelSlot` keeps one kept context per model (D3, D8: never two contexts), and `switching_speculative_decoding_on_or_off` asserts the release before the other kind is created. (c) is D11's cut-back; a refused cut drops the state, which the spec allows (nothing wrong is kept). (d) no requirement or decision asks for the lock during a run; the lock guards the backend handle, and an MTP error mid-run still releases the whole `ModelSlot` through `release_after_failure`. D11 now describes (b), (c) and (d).

## DEV-9: D11 assumed in its primary form; draft state save is not tolerant of failure
- Ref: tasks.md 6.1, design.md D11
- Planned: 6.1 (user's) confirms that `begin` starts a second request on the same object and what the MTP speculative state holds.
- Implemented: `run_mtp` calls `begin` on the kept `MtpSpeculative` for each request (the primary form, no take-back fallback). `Pair::save_state` returns `None` (no checkpoint) when the draft state or the speculative state cannot be saved, as for a target that cannot be saved. If the draft memory yields an error for `PARTIAL_ONLY`, a hybrid pair would take no checkpoints and reuse only a live state; the live test `live_reuse_speculative_conversation` prints the pair's checkpoints and will show it.
- Why: instructed assumption until the user's 6.1 finding.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. D11 names the primary form and the user decided to assume it until 6.1. Taking no checkpoint when the draft or speculative state cannot be saved keeps the requirement "checkpointed and restored together" (never a target-only checkpoint). Checked against the vendored server: a missing speculative state (`common_speculative_get_state` returning false) is stored empty and restoring it is a no-op, which is what `Pair::restore_state` does with `spec: None`. D11 now states the no-checkpoint rule. If 6.1 finds that `begin` cannot restart the object, D11's take-back fallback applies and this entry is reopened.
- Update after the user's live runs: the `begin` part is confirmed. A second `begin` on the same `MtpSpeculative` works (part of the passing fork test `state_round_trips_and_begin_restarts`), so the primary form holds and the take-back fallback is not needed. In `live_reuse_speculative_conversation` the pair's checkpoints were taken (three, at 465, 977 and 999 tokens, 171,145,512 bytes each for target, draft and speculative state together), so the draft and speculative state can be saved and the no-checkpoint case did not occur. Still open: what `common_speculative_get_state` returns for MTP was not recorded on its own, so task 6.1 stays unticked.
- Update (task 6.1 closed): on the 27B MTP model at fork revision `090e7e15`, `state_round_trips_and_begin_restarts` printed `speculative state: Some(20480) bytes` and passed, as did `prompt_batch_processed`. For MTP `common_speculative_get_state` always returns a state, one row of `n_embd` floats (5120 × 4 bytes for this model), so `Pair::save_state` does not hit the no-checkpoint case for the speculative state. Recorded in D11; task 6.1 is ticked.

## DEV-10: two consumers outside the provider changed, by user decision
- Ref: proposal.md Impact ("no code change expected" for `querymt-cli`; `querymt-agent-services` not listed); tasks.md 5.2
- Planned: 5.2 only confirms that consumers use `input_tokens + cache_read` and reports any that read `input_tokens` alone.
- Implemented: the two consumers found were fixed instead of only reported, as the user decided: `crates/cli/src/chat.rs` (usage log line shows `input_tokens + cache_read`, plus the cached count) and `crates/agent-services/src/export/atif.rs` (`prompt_tokens = input_tokens + cache_read`, `cached_tokens = Some(cache_read)`, and `total_cached_tokens` now accumulates `cache_read`; it was never added to before). Tests added in both packages. proposal.md Impact now lists both packages.
- Why: the new `Usage` contract makes `input_tokens` alone the processed count, so both consumers would under-report the prompt of a llama.cpp response. Summing `total_cached_tokens` goes slightly beyond the two lines named, but without it the trajectory total would contradict the step values.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The two fixes are the user's decision and match it exactly (`chat.rs` `format_usage_line`; `atif.rs` `prompt_tokens = input_tokens + cache_read`, `cached_tokens = Some(cache_read)`). Summing `total_cached_tokens` follows directly from `cached_tokens = cache_read`: `final_metrics` already sums the per-step prompt and completion tokens, and a cached total stuck at 0 would contradict the steps. Neither the specs nor design.md say anything about these consumers. proposal.md Impact and tasks.md 5.2 already reflect the change. I re-ran the 5.2 `rg` and the recorded consumer list is complete: the other production hits either add `cache_read` or carry it next to `input_tokens`, and the rest are in test modules.

## DEV-11: checkpoint size and greedy comparison not recorded for the text path (task 5.3)
- Ref: tasks.md 5.3; design.md Risks ("Checkpoint size is unknown") and Open Questions (checkpoint size of a `qwen35` model)
- Planned: the live run of 5.3 records the output, the size of one checkpoint and any difference between the two greedy runs.
- Implemented: the user ran the three live tests (`live_reuse_two_request_conversation`, `live_reuse_prompt_cache_turned_off`, `live_reuse_greedy_reply_matches_without_the_cache`) by hand on `Qwen3.5-0.8B-Q5_K_M` and on `Qwen3.5-9B-Q5_K_M`; all passed. The checkpoint size and the greedy-comparison line were not captured, so those two recordings are missing for the text path. Task 5.3 is ticked on the passing tests; the missing parts are written in the task and in the Open Questions of design.md. The user may rerun the tests to capture them.
- Why: the user ran the tests by hand and did not keep that output.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The user decided to tick the confirmed tasks and note the gaps. The missing recording contradicts no requirement in the specs and no decision in the design: design.md's Risks and Open Questions treat the checkpoint size as a measurement that can change documented advice, not the design. tasks.md 5.3 and the first Open Question of design.md state the gap. A rerun that captures the size and the greedy line closes it.

## DEV-12: speculative greedy comparison covers only 4 characters (task 7.4)
- Ref: tasks.md 7.4; design.md Risks ("Replies are not bit-identical to a full run")
- Planned: a greedy comparison with and without the cache, with differences reported over the first 64 tokens.
- Implemented: on an MTP model `live_reuse_speculative_greedy_reply_matches_without_the_cache` passed and reported identical replies, but over only 4 characters. That is a weak comparison and says little about a stale state. Task 7.4 is ticked as the user asked and the weakness is written in the task.
- Why: that is what the user's run produced; the reason the reply was so short was not recorded.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. This follows the user's decision to tick the task and note the gap. Task 7.4 asks for a greedy comparison and a recorded output, and both exist; the 64-token figure in design.md Risks describes how far differences are reported, not a pass condition. The weakness is written in task 7.4. A stale state on the speculative path is still covered by the fake-pair scenario tests (7.1 to 7.3) and by the conversation figures (`cache_read 977`). 7.5 is a further live check.
