# Tasks

## 1. Providers

- [x] 1.1 `ChatOutput::refusal`; a refusal with an open item is incomplete, an error finish reason is a failed response (`querymt`).
- [x] 1.2 Anthropic: `schema_enforcement_failed`, refusal explanation.
- [x] 1.3 OpenAI: one Chat Completions mapping, refusals in Chat Completions and Responses; Codex non-streaming refusals.
- [x] 1.4 Google: one mapping, blocked prompts and candidates without content, function calls across chunks.
- [x] 1.5 mistral.rs: one mapping. Compiled only: its tests download models.

## 2. Turn loop

- [x] 2.1 Discard and request again a failed reply, streamed or not. Tests `an_error_reply_is_discarded_and_requested_again`, `non_streamed_error_reply_is_discarded_and_requested_again`.
- [x] 2.2 One decision on how a reply finished (`abnormal_stop`). Tests `valid_calls_run_when_the_reply_finished_normally`, `a_refused_replys_call_is_answered_and_never_runs`, `a_reply_the_provider_broke_off_runs_no_call`.

## 3. Refusals

- [x] 3.1 Leave declined turns out of the effective history, name changed files. Tests `declined_turn_*` in `history.rs` and `history_consistency_tests.rs`.
- [x] 3.2 ACP `refusal`, notice title and reason, desktop notice.

## 4. Run outcome

- [x] 4.1 `RunOutcome` carries the stop; remove `RunCompletionDisposition`. Test `reply_and_run_completed_come_from_one_outcome`.
- [x] 4.2 Outcome and text in the prompt reply, removed by the ACP transports. Tests in `delivery.rs`, `websocket_tests.rs`, `remote_session_actor_ref.rs`.
- [x] 4.3 `chat()` and built-in commands. Tests in `runtime_tests/chat.rs`.

## 5. Delegations and schedules

- [x] 5.1 Delegation. Test `delegate_whose_reply_was_broken_off_is_a_failure`.
- [x] 5.2 Schedules. Test `declined_scheduled_run_counts_as_failed_and_a_limit_does_not`.

## 6. Validation

- [x] 6.1 Docs and CHANGELOG.
- [x] 6.2 Tests and clippy of the changed packages and the packages above them.
- [ ] 6.3 Manual run against a live provider that declines a request: the client shows the refusal, and the next prompt is answered.
