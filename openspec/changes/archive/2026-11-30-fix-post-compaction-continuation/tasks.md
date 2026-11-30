# Tasks

Verification aliases come from .cargo/config.toml:

- `cargo t-runtime` = `cargo nextest run -p querymt-agent-runtime --features remote,oauth,plugin-loaders,api`, and `cargo cl-runtime` is the matching clippy.
- `cargo t-core` / `cargo cl-core` cover querymt-agent-core, and `cargo t-services` / `cargo cl-services` cover querymt-agent-services.
- `cargo t-agent` covers the facade.

Scenario tests are named after their scenario in snake_case. A test only counts when it fails with its fix reverted; record that in the task notes.

Delivery (design "Delivery order"): groups 1–3 land first as their own PR, with 7.1, 7.2 and 7.4 run against that PR. Groups 4–6 follow in a second PR, which reruns group 7.

## 1. What the request follows (D4, R1) and the `after_compaction` trigger (B4)

- [x] 1.1 Add `request_follows` to `crates/agent-core/src/projection.rs`, returning the `last` and `answered` views of D4:
  - kinds: `Prompt`, `ToolResults`, `Notices`, `CompactionSummary`, `AssistantReply { calls }`, `Empty`;
  - tool records are skipped in both views;
  - harness-only user messages (notices and hook context only) are skipped in `answered`;
  - the doc comment states it reads run or effective history, which never holds snapshot records.

  Unit tests:
  - `request_follows_skips_tool_records`
  - `request_follows_skips_notices_for_answered`
  - `request_follows_compaction_summary`
  - `request_follows_compaction_summary_before_a_tool_baseline` (the incident shape: a User `tool_baseline` after the summary still yields `CompactionSummary`)
  - `request_follows_cards_then_notices` (restored cards and a notice message after a summary yield `last = Notices`, `answered = CompactionSummary`)
  - `request_follows_tool_results_with_notice`
  - `request_follows_assistant_with_calls`
  - `request_follows_empty_history`

  Verify: `cargo t-core -E 'test(/request_follows_/)'`.

  Done: 8 of 8 `request_follows_` tests pass. API: `FollowKind` (`Prompt`, `ToolResults`, `Notices`, `CompactionSummary`, `AssistantReply { calls }`, `Empty`) and `RequestFollows { last, answered }`, both `Copy`, in `agent-core::projection`. A message that holds only notices, hook context and tool records counts as `Notices`.
- [x] 1.2 Make `context_hook_trigger` (`agent/execution/transitions.rs`) and `ContextTrigger` use `request_follows(...).answered`, adding `after_compaction`. Make `tool_history::resolve` use `request_follows(...).last` for the pending-call guard and `change_allowed`. Keep the existing tool-history tests green.

  Covers:
  - session-compaction / First request after automatic compaction
  - session-compaction / Request after tool results
  - session-compaction / Request after a prompt following a compaction

  Tests:
  - `first_request_after_automatic_compaction` (context hook receives `after_compaction`)
  - `request_after_tool_results`
  - `request_after_a_prompt_following_a_compaction`

  Verify: `cargo t-runtime -E 'test(/first_request_after_automatic_compaction|request_after_tool_results|request_after_a_prompt_following_a_compaction|tool_history/)'`.

  Done: the verify command runs 25 tests, all pass (the 3 new ones and 22 `tool_history`). `wire_labels_are_unchanged` (not in that filter, passes) now lists `after_compaction`. The new tests are in `transitions.rs` (`genai_trace_tests`), next to `notice_after_a_tool_batch_keeps_the_after_tool_batch_trigger`.

  Revert checks (`context_hook_trigger` mutated, each test run, then restored):
  - `first_request_after_automatic_compaction` fails with the `CompactionSummary` arm removed (the old behaviour).
  - `request_after_tool_results` fails with `.last` instead of `.answered` (a stored notice hides the results).
  - `request_after_a_prompt_following_a_compaction` cannot fail on the old code, by construction: the old code reports `user_prompt` for every non-tool-batch request, which is exactly what this test expects. It therefore does not meet the "fails with its fix reverted" rule and is not a regression test for this change. It is kept only as a guard against an over-broad fix: it fails (checked) with an implementation that reports `after_compaction` whenever the history holds a compaction summary.
  - Review re-check against the actual pre-change `context_hook_trigger`: `first_request_after_automatic_compaction` and `request_after_tool_results` fail, `request_after_a_prompt_following_a_compaction` passes.
  - The `tool_history::resolve` change has no new test; the existing tool-history tests cover it and stay green. The change is behaviour-preserving: every user message maps to `Prompt`/`ToolResults`/`Notices` and every assistant message to `CompactionSummary`/`AssistantReply`, so `change_allowed` equals the old "last non-record message is User" check. "A tool change is allowed right after compaction" (D4) comes from D1's stored notice, not from this change. `follow_kind` classifies an assistant message with calls as `AssistantReply { calls: true }` even if it also holds a `Compaction` part (review fix; compaction never stores that shape), so the pending-call guard matches the old `function_calls()` check exactly.
- [x] 1.3 Document the context hook `trigger` values (`user_prompt`, `after_tool_batch`, `after_compaction`) in `docs/docs/agent/hooks.md`. Add a CHANGELOG.md "Unreleased" **BREAKING** entry: "context hook `trigger` is `after_compaction` for the first request after a compaction (was `user_prompt`)". Verify by reading the diff.

  Done: `docs/docs/agent/hooks.md` (table under "context projection") and CHANGELOG.md ("Unreleased" > "Behavior changes", where the other **BREAKING** entries are; there is no separate Unreleased "Breaking" section). The generated context input schema types `trigger` as a plain string, so it is unchanged.
- [x] 1.4 Group check:
  - `cargo check -p querymt-agent-core`
  - `cargo t-core`
  - `cargo t-runtime -E 'test(/context|tool_history|request_follows/)'`
  - `cargo fmt -p querymt-agent-core -p querymt-agent-runtime -- --check`
  - `cargo cl-core`
  - `cargo cl-runtime`

  Done: `cargo check -p querymt-agent-core` ok; `cargo t-core` 223 passed, 0 failed; `cargo t-runtime -E 'test(/context|tool_history|request_follows/)'` 101 passed, 0 failed; `cargo fmt ... -- --check` clean; `cargo cl-core` and `cargo cl-runtime` clean.

## 2. Continuation after automatic compaction (D1, D2, D3)

D2 keeps today's boundary commit of restored cards, so group 2 adds no queue for them; 2.2 only pins that behaviour with tests.

- [x] 2.1 Add `NoticeSource::Compaction` (`crates/agent-core/src/model.rs`).

  Covers: run-history-consistency / Older build loads the continuation notice.

  Tests:
  - `older_build_loads_the_continuation_notice`: decodes a stored notice part whose source is a value the build does not know as `unknown`, and asserts the projection still sends its text. This is the path an older build takes for `compaction`.
  - a round-trip test showing `compaction` serializes as `"compaction"`.

  Verify: `cargo t-core -E 'test(/older_build_loads_the_continuation_notice|notice_source/)'`.

  Done: `NoticeSource::Compaction` added, serialized as `"compaction"` (`#[serde(other)] Unknown` intact; no exhaustive matches on `NoticeSource` exist in the workspace). Tests `notice_source_compaction_round_trips_as_compaction` and `older_build_loads_the_continuation_notice` (decodes as `Unknown`, `project_request` still sends the text). Verify: 3 passed. Both tests pass by construction (the enum value is the change under test).
- [x] 2.2 Keep `compact_history_with` committing restored repository cards as one user message after the summary (`agent/execution/maintenance.rs`, no code change expected), and pin it with tests once 2.3 is in.

  Covers:
  - run-history-consistency / Repository cards and continuation after an automatic compaction
  - run-history-consistency / Restored cards survive a run that ends before its next request
  - run-history-consistency / Restored cards after a manual compaction

  Tests:
  - `repository_cards_and_continuation_after_an_automatic_compaction` (asserts `[request, summary, cards, notices]` and that the recorded request ends with the notices)
  - `restored_cards_survive_a_run_that_ends_before_its_next_request` (cancel right after `compaction_end`)
  - `restored_cards_after_a_manual_compaction`
  - the existing repository-delivery post-compaction tests still pass

  Verify: `cargo t-runtime -E 'test(/repository_cards_and_continuation_after_an_automatic_compaction|restored_cards_survive_a_run_that_ends_before_its_next_request|restored_cards_after_a_manual_compaction|post_compaction/)'`.

  Done: no code change; the boundary commit is pinned. `repository_cards_and_continuation_after_an_automatic_compaction` and `restored_cards_after_a_manual_compaction` (unit, `maintenance.rs` `continuation_tests`), and the run-level `restored_cards_survive_a_run_that_ends_before_its_next_request` (`history_consistency_tests.rs`): repository delivery on, cards restored by an automatic compaction, run cancelled right after `compaction_end` (a context hook holds the next request until the cancel; 60s timeout so a missed event fails instead of hanging). It asserts one model request in total, the `epoch=1` cards after the summary, and that the next run's first request carries the summary and every card id and matches a reload. Unit companion: `restored_cards_are_committed_with_the_boundary_not_the_queue`. Revert checks: these pin existing behaviour, so reverting 2.3 (R1/R2) leaves them green; reverting the boundary card commit (R3) fails all four. Verify: 3 passed; existing `post_compaction` tests green.
- [x] 2.3 In `run_ai_compaction` (`agent/execution/maintenance.rs`), before returning `Stage::BeforeRequest`:
  - collect the unsent notices (D3) before compacting, from harness-only user messages after the last assistant message (notice parts only);
  - queue the carried notices, deduplicated by `(source, content)` and without `AgentMode`/`Compaction`;
  - queue the `Compaction` continuation notice (fixed `<system-reminder>` text).

  Covers:
  - run-history-consistency / Continuation notice after automatic compaction
  - run-history-consistency / Continuation and mode reminder share one message
  - run-history-consistency / Manual compaction stores no continuation
  - run-history-consistency / Stop-hook continuation survives a compaction before notices are stored
  - run-history-consistency / Stop-hook continuation survives a compaction after notices are stored
  - run-history-consistency / Mode reminder is not duplicated
  - run-history-consistency / Request after automatic compaction ends with a user turn

  Tests: `continuation_notice_after_automatic_compaction` (also reloads the session and checks the notice is after the boundary), `continuation_and_mode_reminder_share_one_message`, `manual_compaction_stores_no_continuation`, `stop_hook_continuation_survives_a_compaction_before_notices_are_stored`, `stop_hook_continuation_survives_a_compaction_after_notices_are_stored` (prepared request over the context window), `mode_reminder_is_not_duplicated`, `notices_after_restored_cards_survive_a_second_compaction` (trigger B fires again before the next request; the notices after the cards are carried), and `request_after_automatic_compaction_ends_with_a_user_turn`. The last one is the incident shape: a coder-like agent with no mode reminder, no repository knowledge, no run objective and `tool_updates` on (so a tool baseline is stored after the summary); it asserts the recorded request ends with the continuation user message.

  Extend `genai_compacted_requires_retained_typed_effective_summary` and "Request after a mid-run compaction matches a reload" to assert `request_follows(history).last == Notices` and that the recorded request ends with the continuation notice. Do not assert the role of the last stored message: in the incident it was a User `tool_baseline`.

  Verify: `cargo t-runtime -E 'test(/continuation_notice_after_automatic_compaction|continuation_and_mode_reminder_share_one_message|manual_compaction_stores_no_continuation|stop_hook_continuation_survives|mode_reminder_is_not_duplicated|notices_after_restored_cards_survive_a_second_compaction|request_after_automatic_compaction_ends_with_a_user_turn|mid_run_compaction|genai_compacted/)'`.

  Done: `run_ai_compaction` collects unsent notices (`unsent_notices`) before compacting, queues the carried ones at the front of the queue (deduplicated by `(source, content)`, skipping `AgentMode`/`Compaction`), then queues the `Compaction` continuation (`COMPACTION_CONTINUATION_NOTICE`, a fixed `<system-reminder>`). It is queued only after a `Completed` compaction; manual `/compact` queues nothing. The splice at index 0 happens outside any `HookCx` checkpoint, so rollback by length is unaffected. Trigger B is reached through a `#[cfg(test)]` seam, `AgentConfig::context_window_override` (builder `with_context_window_override`); outside tests the window lookup is unchanged.

  Tests: run-level (`history_consistency_tests.rs`) `continuation_notice_after_automatic_compaction` (with reload), `continuation_and_mode_reminder_share_one_message`, `stop_hook_continuation_survives_a_compaction_before_notices_are_stored`, `stop_hook_continuation_survives_a_compaction_after_notices_are_stored` (prepared request over the window via the seam), `request_after_automatic_compaction_ends_with_a_user_turn` (`tool_updates` provider; stored `[request, summary, notices, tool_baseline]`); unit (`maintenance.rs`) `manual_compaction_stores_no_continuation`, `mode_reminder_is_not_duplicated`, `a_notice_already_queued_is_not_queued_twice`, `notices_after_restored_cards_survive_a_second_compaction`, `run_ai_compaction_carries_a_stored_stop_hook_reason`. Extended `request_after_a_mid_run_compaction_matches_a_reload` and `genai_compacted_requires_retained_typed_effective_summary` (assert `request_follows(..).last == Notices` and the request ends with the continuation; no assertion on the last stored role).

  Revert checks: R1 (continuation not queued) fails every test that asserts the notice or the request ending, including the extended mid-run test (reviewer re-checked `request_after_automatic_compaction_ends_with_a_user_turn`). R2 (carry removed) fails `stop_hook_continuation_survives_a_compaction_after_notices_are_stored`, `run_ai_compaction_carries_a_stored_stop_hook_reason` and `notices_after_restored_cards_survive_a_second_compaction`. Pass by construction: `manual_compaction_stores_no_continuation`, `mode_reminder_is_not_duplicated` (guard against carrying `AgentMode`), and the `genai_compacted…` extension (the test queues the notice itself; it pins the shape only). Verify: 10 passed.

  Scope note: `notices_after_restored_cards_survive_a_second_compaction` does not assert that the restored cards are selected again after the second compaction. They are not, within one run: the second compaction's history `[request, summary, cards, notices]` holds no prompt and no enriched `index` call to select from (`repository_delivery::post_compaction_contexts`). That is a known limitation of repository delivery and outside this change; design D3 says so.
- [x] 2.4 Delegation-level regression, as a new test next to `test_delegation_compaction_success_continues` (`delegation_loop_tests.rs`, which stays unchanged). Add `DelegateBehavior::ContextThresholdCompactionRefusesPrefill` (`test_utils/delegation.rs`): the delegate's first chat call returns the summary; every later call returns `LLMError::InvalidRequest("This model does not support assistant message prefill. The conversation must end with a user message.")` when `messages.last()` is an assistant message, and otherwise asserts the last message is the `compaction` continuation notice and returns "Task complete". The delegate runs with `run_objective` off, no mode reminder, no repository knowledge and a model profile with `tool_updates` on.

  Covers: run-history-consistency / Request after a provider that refuses prefill.

  Tests:
  - `request_after_a_provider_that_refuses_prefill` (trigger A, step-start threshold)
  - `request_after_a_provider_that_refuses_prefill_over_the_window` (trigger B, prepared request over the context window)

  Both assert the delegation completes, no `delegation_failed` is emitted, and the delegate's stored history holds the `compaction` notice after the summary. Record that they fail with 2.3 reverted in a build where D5 (b) is also reverted (otherwise D5 hides the missing notice).

  Verify: `cargo t-runtime -E 'test(/request_after_a_provider_that_refuses_prefill|test_delegation_compaction_success_continues/)'`.

  Done: `DelegateBehavior::ContextThresholdCompactionRefusesPrefill` (trigger A) and `DelegateBehavior::RequestOverTheWindowRefusesPrefill` (trigger B, no middleware, a window of `DELEGATE_CONTEXT_WINDOW_TOKENS` = 8,000 via the seam, objective about twice that) in `test_utils/delegation.rs`; both refuse a request ending on an assistant message with the prefill `InvalidRequest`, and declare `tool_updates`. Tests `request_after_a_provider_that_refuses_prefill` and `request_after_a_provider_that_refuses_prefill_over_the_window` (`delegation_loop_tests.rs`, shared helper `assert_delegate_continues_after_compaction`) assert the delegation completes, no `delegation_failed`, and the `compaction` notice after the summary in the delegate's stored history. `test_delegation_compaction_success_continues` unchanged. Revert check: both fail with 2.3's continuation removed (D5 (b) not yet in the tree, so nothing masks it). Verify: 3 passed.
- [x] 2.5 Update `docs/docs/agent/configuration.md` (compaction section), or the page that describes automatic compaction, to say that a continuation notice is stored after an automatic compaction. Add a CHANGELOG.md "Unreleased" "Fixed" entry: runs continue after automatic compaction on models that reject assistant prefill. Verify by reading the diff.

  Done: `docs/docs/agent/configuration.md` compaction section describes the stored continuation notice (automatic only, not `/compact`; older builds load it as `unknown`). CHANGELOG.md "Unreleased" "Fixed" entry added. Checked by reading the diff.
- [x] 2.6 Group check:
  - `cargo t-core`
  - `cargo t-runtime`
  - `cargo fmt -p querymt-agent-core -p querymt-agent-runtime -- --check`
  - `cargo cl-core`
  - `cargo cl-runtime`

  Done: `cargo t-core` 225 passed; `cargo t-runtime` 3113 passed, 7 skipped, 0 failed; `cargo fmt -p querymt-agent-core -p querymt-agent-runtime -- --check` clean; `cargo cl-core` and `cargo cl-runtime` clean. Note: a `#[cfg(test)]` line in `transitions.rs` hides that file's dispatch sites from `dispatch_coverage_tests`, so the seam's helper lives in `agent_config.rs`.

## 3. Request-shape check (D5, B3)

- [x] 3.1 Layer (a): in `HookEngine::run_context` (`hooks/engine.rs`), reject a context hook replacement whose last message is not user-role when the messages it received ended on a user-role message. Use the existing rejection path (control notice naming the reason, the received messages are kept). No assertion.

  Covers: run-history-consistency / Context hook that ends the request on an assistant message.

  Test: `context_hook_that_ends_the_request_on_an_assistant_message` (asserts the control notice, the recorded request ends with the user message, and nothing extra is stored). The existing context-hook replacement tests stay green.

  Verify: `cargo t-runtime -E 'test(/context_hook_that_ends_the_request_on_an_assistant_message|run_context/)'`.

  Done: `keeps_user_turn_ending` added to the acceptance check in `HookEngine::run_context` (`hooks/engine.rs`). A rejected replacement goes through the existing path: a control notice ("Ignoring invalid message projection … not a user message …"), and the received messages are kept. The rejection reason now names the check that actually failed (the old fallback chose between the two tool-related reasons by tool identity only). Test `context_hook_that_ends_the_request_on_an_assistant_message` (run level, `history_consistency_tests.rs`): the hook answers `[user, assistant]`; the test asserts the control notice, that the request ends with the prompt "run 0" and holds neither hook message, two effective stored messages, and a match with a reload. The `hook_*` case of the existing `genai_compacted_requires_retained_typed_effective_summary` (`transitions.rs`) replaced the messages with one assistant message; it now ends its replacement on a user message. The `run_context` part of the verify filter matches no test name; the existing context-hook tests are covered by the 3.4 full run. Revert check (run): with `keeps_user_turn_ending` returning `true`, the test fails. Verify: passed.
- [x] 3.2 Layer (b): in `prepare_model_request` (`agent/execution/mod.rs`), right after `store_pending_notices`: when `request_follows(turn.history).last` is `CompactionSummary` or `AssistantReply { calls: false }`, store a `Compaction` continuation notice through the notice path, log `error!` with the session id and the classification, emit `AgentEventKind::HookNotice { is_error: true }`, and `debug_assert!`.

  Covers: run-history-consistency / Stored history that ends on a compaction summary is completed and reported.

  Tests:
  - `stored_history_that_ends_on_a_compaction_summary_is_completed_and_reported`: a pure helper test of the check (classification → repair decision) plus a run-level test built with the check's assertion routed through a test hook, or `#[should_panic(expected = ...)]` in debug and the stored notice in a release-profile run. Record the chosen form here.
  - the history built by hand is `[request, summary, tool_baseline]`, so the test fails if the check reads the role instead of `request_follows`.

  Verify: `cargo t-runtime -E 'test(/stored_history_that_ends_on_a_compaction_summary/)'`.

  Done: `complete_stored_history` (`agent/execution/mod.rs`) runs right after `store_pending_notices`. When `leaves_request_on_assistant(request_follows(..).last)`, it queues and stores a `Compaction` continuation (`COMPACTION_CONTINUATION_NOTICE`) through the notice path. `report_request_shape_repair` then logs `error!` with the session id and the classification and emits `HookNotice { event_name: "request_shape", is_error: true }`; the `debug_assert!` follows.

  Chosen form: a test seam, `AgentConfig::stored_shape_check` (`StoredShapeCheck`, `cfg(test)` only; `Asserting` by default, `Observing` repairs without the assertion, `Off` skips layer (b)). Its helpers live in `agent_config.rs` so no `cfg(test)` line hides dispatch sites from `dispatch_coverage_tests`.

  Tests:
  - pure helper: `only_a_summary_or_a_reply_without_calls_is_repaired` (`execution/mod.rs` `request_shape_tests`, every `FollowKind`);
  - `stored_history_that_ends_on_a_compaction_summary_is_completed_and_reported` (`transitions.rs` `genai_trace_tests`, `Observing`): history `[request, summary, tool_baseline]` through `prepare_model_request`; asserts the request ends with the continuation, the stored `Compaction` notice, `request_follows(..).last == Notices`, and one error event;
  - `stored_history_that_ends_on_a_compaction_summary_trips_the_assertion` (`Asserting`, `#[should_panic(expected = "stored history ends on CompactionSummary")]`).

  Deviation: `a_resumed_session_does_not_reinject_index_cards_already_in_history` (`execution_tests.rs`) now stores the next prompt before the resumed run. It started a run from a history ending on the previous final reply, which layer (b) repairs and asserts on. Production always stores the prompt before the run.

  Revert checks (run): with layer (b) removed, both run-level tests fail. With the check reading the role of the last stored message instead of `request_follows`, both fail (the User `tool_baseline` hides the summary). Verify: 2 passed (plus the helper test).
- [x] 3.3 Layer (c): in `transition_before_llm_call` (`agent/execution/transitions.rs`), after the request tail is appended and next to `answer_unanswered_tool_calls`, call a pure `ensure_user_turn(&mut Vec<ChatMessage>) -> bool`. When it repairs, log `error!` with the session id and `request_follows(history)`, and emit the same error `HookNotice`. No assertion.

  Covers:
  - run-history-consistency / Outgoing request ending on an assistant message is completed and reported
  - run-history-consistency / Same request shape for every provider

  Tests:
  - `ensure_user_turn_*` unit tests (ends on user: untouched; ends on assistant: one continuation appended; empty: untouched).
  - `outgoing_request_ending_on_an_assistant_message_is_completed_and_reported`: drives `transition_before_llm_call` with a history that bypasses 3.2 (a test seam that disables layer (b)); asserts the repaired request, the error event, and that nothing extra is stored.
  - `same_request_shape_for_every_provider`: runs one automatically compacted run against recording mocks with the model profiles of Anthropic (`tool_updates` on), OpenAI Chat Completions, OpenAI Responses, Google and llama.cpp. It asserts the same durable messages, a final user message for each, and that no error event was emitted (layers (b) and (c) did not fire). No provider crate is built.

  Verify: `cargo t-runtime -E 'test(/ensure_user_turn|outgoing_request_ending_on_an_assistant_message|same_request_shape_for_every_provider/)'`.

  Done: `ensure_user_turn` (`transitions.rs`) runs after the request tail and after the cache hints, so the request-scoped continuation (`REQUEST_CONTINUATION`, never stored) carries no hint. A repair is reported through the same `report_request_shape_repair` (`error!` with the session id and `request_follows(turn.history)`, error `HookNotice`). No assertion.

  Tests:
  - `ensure_user_turn_leaves_a_request_that_ends_on_a_user_message`, `ensure_user_turn_completes_a_request_that_ends_on_an_assistant_message` (also checks it is idempotent and adds no cache hint), `ensure_user_turn_leaves_an_empty_request`;
  - `outgoing_request_ending_on_an_assistant_message_is_completed_and_reported`: layer (b) `Off`, history `[request, summary, tool_baseline]`; asserts the continuation follows the summary with no hint, no notice of any source is stored, and one error event;
  - `same_request_shape_for_every_provider` (`history_consistency_tests.rs`): `ScriptedProvider::with_capabilities` stands in for Anthropic (breakpoints, all options, `tool_updates`), OpenAI Chat Completions (none), OpenAI Responses (breakpoints, stated provenance), Google (none) and llama.cpp (all options). It asserts that every request ends on a user message, that the request after compaction ends with the continuation, that no error notice is emitted, a match with a reload, and the same durable requests and stored messages across all five.

  Revert checks (run): with the `ensure_user_turn` call removed from `transition_before_llm_call`, `outgoing_request_ending_on_an_assistant_message_is_completed_and_reported` fails. The `ensure_user_turn_*` unit tests test the function itself, so they still pass with the call removed. `same_request_shape_for_every_provider` passes by construction with respect to group 3 (it shows that layers (b) and (c) do not fire). With 2.3's continuation removed, it fails: layer (b) repairs and trips its assertion. Verify: 5 passed.
- [x] 3.4 Group check:
  - `cargo t-runtime`
  - `cargo fmt -p querymt-agent-runtime -- --check`
  - `cargo cl-runtime`

  Done: `cargo t-runtime` 3122 passed, 7 skipped, 0 failed; `cargo fmt -p querymt-agent-runtime -- --check` clean; `cargo cl-runtime` clean.

## 4. One summary pipeline for compaction and handoff (D6, B5)

- [x] 4.1 Extract `summarize_history` from `compact_history_with` (`agent/execution/maintenance.rs`). It covers the pre hook, the model or hook summary, validation, the active-task section, the post hook and the final validation, and returns `Blocked`, `PriceLimit` or `Summary`. `compact_history_with` keeps the events and the boundary commit. All existing compaction tests pass unchanged. Verify: `cargo t-runtime -E 'test(/compact|compaction/)'`.

  Done: `summarize_history` (`maintenance.rs`) takes a `SummaryContext` (session handle, ids, cwd, permission mode, trigger, prompt limit, cancel token, cycle, active task, optional run for turn authority, optional compaction `lifecycle`) and returns `SummaryOutcome` (`Blocked`, `PriceLimit`, `Summary`). Without a `lifecycle` (handoff) it emits no `compaction_start` and no terminal event; with one (compaction) the start event, the main-model-error check and every terminal event are as before. `compaction_ledger` now takes the session id and cycle instead of the `TurnEnv`. `resolve_compaction_model` had no caller left and is removed (`compaction_target` + `build_compaction_model` are what both paths use). Verify: 170 passed, 0 failed (all existing compaction tests unchanged).
- [x] 4.2 Make `summarize_in_runtime` (`agent/handle/ext_worktree_ops.rs`) use `summarize_history` with:
  - `trigger = "handoff"`;
  - a fresh UUIDv7 `turn_id` used for both hooks;
  - the previous owner's active task;
  - the existing maintenance ledger and admin cancel.

  Return the latest compaction summary without hooks or request when `request_follows(...).answered` is `CompactionSummary`. Add a blocked outcome to `HandoffHost::summarize` (`crates/agent-services/src/worktree/ops.rs`), and map it to `WorktreeOpError::rejected("summary_blocked", reason)` before any session is created.

  Covers:
  - session-compaction / Hook blocks a handoff summary
  - session-compaction / Hook supplies a handoff summary
  - session-compaction / Post-compaction hook appends to a handoff summary
  - session-compaction / Active task in a handoff summary
  - session-compaction / Handoff right after a compaction
  - session-compaction / Work after the compaction
  - git-worktree-workspaces / Handoff summary blocked by a hook
  - git-worktree-workspaces / Handoff summary reuses a current compaction
  - git-worktree-workspaces / Handoff with a summary (existing test stays green)

  Tests:
  - `hook_blocks_a_handoff_summary`
  - `hook_supplies_a_handoff_summary`
  - `post_compaction_hook_appends_to_a_handoff_summary`
  - `active_task_in_a_handoff_summary`
  - `handoff_right_after_a_compaction` (asserts no provider call and no recorded cost)
  - `work_after_the_compaction`
  - `handoff_summary_blocked_by_a_hook` (asserts no session row, owner unchanged)
  - `handoff_summary_reuses_a_current_compaction`

  Verify:
  - `cargo t-runtime -E 'test(/handoff_summary|hook_blocks_a_handoff_summary|hook_supplies_a_handoff_summary|post_compaction_hook_appends_to_a_handoff_summary|active_task_in_a_handoff_summary|handoff_right_after_a_compaction|work_after_the_compaction|handoff_with_a_summary/)'`
  - `cargo t-services -E 'test(/handoff/)'`

  Done: `HandoffHost::summarize` returns `HandoffSummary` (`Empty`, `Summary(String)`, `Blocked(String)`, exported from `querymt-agent-services::worktree`); `WorktreeOps::handoff_announced` maps `Blocked` to `WorktreeOpError::rejected("summary_blocked", reason)` before `create_pending_successor`. `LocalAgentHandle::summarize_in_runtime` returns a current compaction summary (`current_compaction_summary`, via `request_follows(..).answered == CompactionSummary`) without hooks or request; otherwise it calls `summarize_history` with `trigger = "handoff"` (`TRIGGER_HANDOFF`), one fresh UUIDv7 `turn_id`, the owner's active task from `get_current_task`, a maintenance cycle ledger, the owner's cwd and the agent's default mode for the hooks' `permission_mode` (the owner's actor is unloaded, so its live mode is not available), and the admin cancel token. A cancel is honoured as before (`summary_cancelled`, checked after the pipeline returns); a price-limit refusal is still `summary_failed` "summary not requested: price limit reached ...".

  Tests: these need the worktree fixture, which lives in the facade crate, so they are in `crates/agent/src/runtime_tests/handle/worktree_ops_ext.rs` and run with `cargo t-agent`, not `cargo t-runtime`: `hook_blocks_a_handoff_summary` (also asserts trigger/session/turn id and no post hook), `handoff_summary_blocked_by_a_hook` (no session row, owner unchanged), `hook_supplies_a_handoff_summary` (no request, post hook sees `summary_source = hook`), `post_compaction_hook_appends_to_a_handoff_summary` (one turn id for both hooks), `active_task_in_a_handoff_summary`, `handoff_right_after_a_compaction` (history `[request, summary, compaction notice, tool_baseline]`: `chat` expected 0 times and neither hook ran; no request means no ledger and no recorded cost), `handoff_summary_reuses_a_current_compaction`, `work_after_the_compaction`. The existing `handoff_summary_is_opt_in_and_seeds_the_successor`, `handoff_summary_failure_creates_nothing_and_keeps_ownership`, the compaction-policy, price-limit and `cancelling_the_owner_stops_a_handoff_summary_in_flight` tests pass unchanged.

  Revert check: with `current_compaction_summary` forced to `None`, `handoff_right_after_a_compaction` and `handoff_summary_reuses_a_current_compaction` fail. The hook tests fail by construction against the old `summarize_in_runtime`, which ran no hook.

  Verify: `cargo t-agent -E 'test(/handoff|hook_blocks_a_handoff_summary|hook_supplies_a_handoff_summary|post_compaction_hook_appends_to_a_handoff_summary|active_task_in_a_handoff_summary|work_after_the_compaction|cancelling_the_owner/)'` 23 passed; `cargo t-services` 1118 passed (no handoff-named services test changed; the `HandoffHost` trait has no services-side fake).
- [x] 4.3 Docs and changelog:
  - `docs/docs/agent/hooks.md`: `pre_compaction`/`post_compaction` also run for worktree handoff summaries with `trigger = "handoff"`, and a block refuses the handoff with `summary_blocked`.
  - The worktree docs page that describes `/worktree handoff --summary`: reuse of a current compaction summary, and the new refusal code.
  - CHANGELOG.md "Unreleased" **BREAKING** entry: compaction hooks run on handoff summaries.

  Verify by reading the diff.

  Done: `docs/docs/agent/hooks.md` (compaction hook trigger values incl. `handoff`, current-summary reuse, and the `summary_blocked` refusal under "pre_compaction block"), `docs/docs/agent/worktrees.md` (refusal-code table and the handoff "Summary" paragraph), CHANGELOG.md "Unreleased" > "Behavior changes" **BREAKING** entry. `crates/agent-runtime/knowledge/execution.md` updated for the shared pipeline. Checked by reading the diff.
- [x] 4.4 Group check:
  - `cargo check -p querymt-agent-services`
  - `cargo t-services`
  - `cargo t-runtime`
  - `cargo fmt -p querymt-agent-services -p querymt-agent-runtime -- --check`
  - `cargo cl-services`
  - `cargo cl-runtime`

  Done: `cargo check -p querymt-agent-services` ok; `cargo t-services` 1118 passed, 4 skipped; `cargo t-runtime` 3122 passed (1 leaky), 7 skipped, 0 failed; `cargo fmt -p querymt-agent-services -p querymt-agent-runtime -p querymt-agent -- --check` clean; `cargo cl-services`, `cargo cl-runtime` and `cargo cl-agent` clean; `cargo t-agent -E 'test(/worktree|handoff|compact/)'` 87 passed.

  Fix found on the way (not in the plan): `with_context_window_override`, the `cfg(test)` seam added in 2.3/2.4, was used by `test_utils/delegation.rs`, which compiles under the `test-support` feature, so `cargo t-agent` (and every downstream test build) failed to compile. The seam (`context_window_override` field, builder field and method, `AgentConfig::context_window`) is now `cfg(any(test, feature = "test-support"))`. It does not exist in production builds.

## 5. Delegation brief reuses a current compaction summary (B6)

- [x] 5.1 Make `DelegationSummarizer::compaction_as_summary` (`delegation/summarizer.rs`) apply in either case of D4:
  - `answered` is `CompactionSummary`;
  - `answered` is an assistant reply whose only calls are `delegate` and whose previous answered message is the summary.

  Covers:
  - agent-delegation / Delegation right after the delegator compacted
  - agent-delegation / Delegator worked after its compaction

  Tests:
  - `delegation_right_after_the_delegator_compacted` (asserts strategy `compaction`, no provider call, no recorded summary cost)
  - `delegator_worked_after_its_compaction`
  - the existing summarizer tests stay green

  Verify: `cargo t-runtime -E 'test(/delegation_right_after_the_delegator_compacted|delegator_worked_after_its_compaction|summarizer/)'`.

  Done: `compaction_as_summary` (`delegation/summarizer.rs`) uses `request_follows(history).answered`: `CompactionSummary`, or an assistant reply whose calls are all `delegate` (and at least one) with `request_follows(&history[..reply]).answered == CompactionSummary`; it returns the latest compaction summary before that point. Tests in `accounting_tests`: `delegation_right_after_the_delegator_compacted` (history `[request, summary, notice, tool_baseline, assistant(delegate)]` and the same without the reply: strategy span attribute `compaction`, 0 chat and 0 stream calls, 0 recorded attempts), `delegator_worked_after_its_compaction` (tool results then `delegate`: the brief comes from the provider, one call), and the guard `a_reply_with_other_calls_after_the_compaction_is_not_current` (`delegate` plus `shell` in one reply). Revert check: with the assistant-reply arm disabled, `delegation_right_after_the_delegator_compacted` fails (the other two pass: they pin that the shortcut does not over-apply). Verify: 40 passed (3 new + existing summarizer tests).
- [x] 5.2 Group check:
  - `cargo t-runtime`
  - `cargo fmt -p querymt-agent-runtime -- --check`
  - `cargo cl-runtime`

  Done: `cargo t-runtime` 3125 passed, 7 skipped, 0 failed; `cargo fmt -p querymt-agent-runtime -- --check` clean; `cargo cl-runtime` clean.

## 6. Delegation handoff seeds the latest compaction summary (D7, B7)

- [x] 6.1 In the delegation handoff path (`delegation/core.rs` `begin_delegation_handoff` → `agent/session_materializer.rs` `create_handoff_delegation_session`):
  - decide eligibility (D7): the previous owner is the workspace's current owner; it is eligible when it is a delegate session of this delegating session whose delegation record is failed or cancelled, or whose `target_agent_id` equals the new delegation's. Otherwise skip seeding and announce `summary_seeded = false`;
  - read the previous owner's effective history;
  - when it starts with a compaction pair, take the summary, and add the "continued after this summary" line when anything other than notices or tool records follows it;
  - seed the pair into the pending successor before the ownership commit, reusing the logic of `seed_summary_in_runtime`;
  - on a seeding failure, discard the successor through the existing failed-start path;
  - pass `summary_seeded` to `announce_handoff`.

  Covers:
  - git-worktree-workspaces / Delegation handoff seeds the previous owner's compaction summary
  - git-worktree-workspaces / Same agent continues a completed delegation
  - git-worktree-workspaces / Different agent after a completed delegation
  - git-worktree-workspaces / Seeded summary is older than the previous owner's last work
  - git-worktree-workspaces / Seeding fails
  - git-worktree-workspaces / Delegation handoff to a delegate session (never compacted or not eligible: unchanged, `summary_seeded = false`)
  - git-worktree-workspaces / Delegate successor fails to start (existing test stays green)
  - isolated-delegation / Handoff from a delegate that failed after compacting
  - isolated-delegation / Reviewer after a completed coder is not seeded
  - isolated-delegation / Handoff from a failed or cancelled delegation (existing test stays green)

  Tests in `delegation/handoff_tests.rs`:
  - `delegation_handoff_seeds_the_previous_owners_compaction_summary` (failed previous delegation; asserts the first two stored messages of the delegate, the order before the delegation prompt, and `summary_seeded = true` on the event)
  - `same_agent_continues_a_completed_delegation`
  - `different_agent_after_a_completed_delegation` and `reviewer_after_a_completed_coder_is_not_seeded` (no seed, `summary_seeded = false`)
  - `seeded_summary_is_older_than_the_previous_owners_last_work`
  - `seeded_summary_after_a_continuation_notice_is_current`: previous owner history `[request, summary, compaction notice, tool_baseline]` gets no "continued after this summary" line
  - `seeded_summary_from_a_pre_fix_session`: previous owner history `[request, summary, tool_baseline]` (as stored by builds before this change) is seeded without the line
  - `seeding_fails` (store fault injection; asserts the owner is unchanged and the workspace is ready)
  - `handoff_from_a_delegate_that_failed_after_compacting` (the incident replayed): add a `DelegateBehavior` whose delegate compacts, stores the continuation notice, and then fails its next request with a non-retryable provider error; the planner re-delegates with `handoff_from` to the same agent, and the new delegate starts with the summary

  Verify: `cargo t-runtime -E 'test(/delegation_handoff_seeds|same_agent_continues_a_completed_delegation|different_agent_after_a_completed_delegation|reviewer_after_a_completed_coder_is_not_seeded|seeded_summary_|seeding_fails|handoff_from_a_delegate_that_failed_after_compacting|handoff_from_a_failed_or_cancelled_delegation|delegate_successor_fails_to_start|delegation_handoff_to_a_delegate_session/)'`.

  Done: `handoff_summary_seed` (`delegation/core.rs`) runs after `begin_delegation_handoff` and before the successor is created. Eligibility: the previous owner's session is found in the delegating session's stream (`history_window::summarize_history(..).summary.child_sessions`, the `SessionForked` links, which name the delegation), its delegation record is read with `get_delegation`, and the handoff is eligible when that delegation is `Failed`/`Cancelled` or its `target_agent_id` equals the new delegation's. Otherwise, or when no link is found (the owner is not a delegate of this session), nothing is seeded. The previous owner's effective history (`get_effective_history`, which starts at its latest compaction) supplies the summary; `request_follows(..).answered != CompactionSummary` adds the line "The previous owner continued after this summary; its later edits are in this workspace." A read failure is logged and seeds nothing. The seed travels through `MemberAgent`/`LocalAgentHandle::create_handoff_delegation_session` into `PreallocatedWorkspace::Handoff { seed }`; `prepare_new_session_with_workspace` stores the pair (`SessionMaterializer::seed_handoff_summary`, now shared with `seed_summary_in_runtime`) after the successor row exists and before `pending.commit`. A store failure discards the successor and fails the delegation through the existing failed-start path (the previous owner keeps the workspace). `announce_handoff` receives `summary_seeded`.

  Tests (`delegation/handoff_tests.rs`, all 9 named in the task plus the existing ones): `delegation_handoff_seeds_the_previous_owners_compaction_summary` (also asserts the prompt follows the pair and `summary_seeded = true` on the event), `same_agent_continues_a_completed_delegation`, `different_agent_after_a_completed_delegation`, `reviewer_after_a_completed_coder_is_not_seeded`, `seeded_summary_is_older_than_the_previous_owners_last_work`, `seeded_summary_after_a_continuation_notice_is_current`, `seeded_summary_from_a_pre_fix_session`, `seeding_fails` (a SQLite trigger rejecting inserts into `messages` through `conn_for_test`; asserts the delegation fails with the store error, workspace `Ready`, owner unchanged, not marked transferred, successor row discarded), `handoff_from_a_delegate_that_failed_after_compacting` (new `DelegateBehavior::ContextThresholdCompactionThenFails`: the delegate compacts, then every request fails with a non-retryable `InvalidRequest`; the reviewer's delegate starts with that summary). Revert checks: with the seed discarded in `core.rs`, 7 of the 9 fail (all but the two "not seeded" tests, which guard against over-seeding); with the eligibility check disabled, the two "not seeded" tests fail. Verify: 12 passed (the verify command, including the existing `handoff_from_a_failed_or_cancelled_delegation`, `delegate_successor_fails_to_start` and `delegation_handoff_to_a_delegate_session`).
- [x] 6.2 Update the delegation and worktree docs (`docs/docs` pages describing `handoff_from`) to state when the delegate starts with the previous owner's latest compaction summary (previous delegation failed or cancelled, or same agent). Add a CHANGELOG.md "Unreleased" "Changed" entry. Verify by reading the diff.

  Done: `docs/docs/agent/worktrees.md` ("Delegating to a successor") and `docs/docs/agent/delegation.md` (`handoff_from`), plus a CHANGELOG.md "Unreleased" > "Behavior changes" entry (the section the other Unreleased behaviour entries use; there is no "Changed" subsection), which also mentions the planning-brief reuse of 5.1. Checked by reading the diff.
- [x] 6.3 Group check:
  - `cargo t-runtime`
  - `cargo fmt -p querymt-agent-runtime -- --check`
  - `cargo cl-runtime`

  Done: `cargo t-runtime` 3134 passed (1 leaky), 7 skipped, 0 failed; `cargo fmt -p querymt-agent-runtime -p querymt-agent-services -p querymt-agent -- --check` clean; `cargo cl-runtime` clean.

## 7. Integration

- [x] 7.1 Downstream packages:
  - `cargo tree -i querymt-agent-core --workspace --depth 1` and `cargo tree -i querymt-agent-services --workspace --depth 1`, recording the list here;
  - `cargo t-agent --no-run`;
  - `cargo t-gpui --no-run`, confirming querymt-gpui does not branch on notice source or the handoff refusal code;
  - confirming querymt-gpui needs no change for a delegate session that opens with a seeded compaction pair and no live compaction events, and for the D5 error `HookNotice`;
  - `cargo check -p querymt-agent-py` with `PYO3_PYTHON` set, if it is in the reverse-dependency list.

  The querymt-desktop follow-up (handoff refusal `summary_blocked`, seeded delegation-handoff summaries, the D5 error notice) is dropped: querymt-desktop work is abandoned, so no issue is filed.

  Progress (not ticked, see the open items):
  - `cargo tree -i querymt-agent-core --workspace --depth 1`: querymt-agent, querymt-agent-index, querymt-agent-knowledge, querymt-agent-runtime, querymt-agent-services, querymt-agent-sqlite (dev-dependencies: agent, runtime, services, sqlite).
  - `cargo tree -i querymt-agent-services --workspace --depth 1`: querymt-agent, querymt-agent-runtime (dev-dependencies: agent, runtime).
  - `cargo t-agent --no-run` builds; `cargo t-agent -E 'test(/worktree|handoff|compact/)'` 87 passed, `test(/handoff/)` 22 passed. `cargo t-gpui --no-run` builds. querymt-gpui does not branch on notice source or on the handoff refusal code (the only mention of `summary_seeded` there is a fixture in `ui/worktree.rs`).
  - `cargo check -p querymt-agent-py`: not run. It is not in the direct reverse-dependency list (it reaches the changed code only through the facade), nothing under `crates/py` or the mobile FFI implements `HandoffHost` or calls `WorktreeOps`, and this machine has Python 3.9.6 only (`abi3-py310` needs 3.10+).
  - querymt-gpui needs no change, decided with the maintainer instead of adding a test that would assert something false. A seeded compaction pair renders no compaction row: clients (`agent-session-core/src/project.rs`, querymt-gpui) build compaction rows from `compaction_*` events, and history replay never turns a stored `Compaction` message part into one. That holds for this change's delegation-handoff seed and for the existing `/worktree handoff --summary` seed alike, so the delegate simply opens at its prompt (the proposal's client note says so). The D5 error `HookNotice` reaches ACP as a `Notice` with `NoticeSeverity::Error` for clients that advertise `notices` (`acp/shared.rs`, existing test around line 11077; live only, like every `HookNotice`); querymt-gpui does not advertise `notices` and has no handling for it, so it shows no notice for any hook notice. No golden case was added.
- [x] 7.2 Replay check against the incident data (manual, no paid provider, not a gate): load copies of sessions `01a22609-2e9a-758d-b8d5-5db21f8a06e0` and `01a22679-4caf-75ef-afe7-ea483e6d0f15` from a local `~/.qmt/sessions.db` into a test store, prepare the request that failed, and confirm it now ends with a continuation notice and that D5 (b) reports it (these stored histories predate D1). If the histories cannot be loaded offline, record that and rely on 2.3/2.4/3.2.

  Progress: both sessions exist in the local `~/.qmt/sessions.db` (rows 8611 and 8621, fork origin `delegation`). A read-only query shows each ends `... tool_result+snapshot (U), compaction_request (U), compaction (A), tool_baseline (U), turn_snapshot_patch (A)`: the incident shape of D4/D5 (the last non-record message is the summary). The full replay (copy both sessions into a test store, run `prepare_model_request`, observe layer (b)) was not done; the 4.6 GB database is not copied, and the hand-built `[request, summary, tool_baseline]` history of `stored_history_that_ends_on_a_compaction_summary_is_completed_and_reported` (3.2) exercises exactly that shape.
- [x] 7.3 The unchanged scenarios carried in the MODIFIED requirements stay covered by their existing tests:
  - isolated-delegation: Reviewer takes over a coder's worktree, Second round after a review, Handoff is disclosed to the caller and hooks (`delegation/handoff_tests.rs`: `reviewer_takes_over_a_coders_worktree`, `second_round_after_a_review`, `handoff_is_disclosed_to_the_caller_and_hooks`);
  - git-worktree-workspaces: Clean handoff from an idle owner, Owner still active, Not the owner or not ready, Crash during handoff, Native command reply, Handoff announced on every surface. Locate these in the worktree-ops and ACP handoff tests and record their names here.

  Verify: `cargo t-runtime -E 'test(/reviewer_takes_over_a_coders_worktree|second_round_after_a_review|handoff_is_disclosed_to_the_caller_and_hooks|handoff/)'` and `cargo t-services -E 'test(/handoff/)'`.

  Done: `cargo t-runtime` with that filter 29 passed; `cargo t-services -E 'test(/handoff/)'` 4 passed; `cargo t-agent -E 'test(/handoff/)'` 22 passed. Existing tests per scenario (all in `crates/agent/src/runtime_tests/handle/worktree_ops_ext.rs` unless noted): Clean handoff from an idle owner `handoff_moves_ownership_without_touching_the_checkout`; Owner still active `handoff_is_refused_while_the_checkout_has_other_activity`; Crash during handoff `handoff_crash_before_transfer_is_completed_by_recovery` and `handoff_crash_after_transfer_leaves_a_recoverable_non_runnable_successor`; Native command reply `handoff_surfaces_agree_and_advertise_capabilities` and `handoff_announcement_reaches_every_attached_connection_before_the_response`; Handoff announced on every surface `handoff_announcement_is_durable_and_replayed_without_an_actor` and `handoff_succeeds_when_the_announcement_cannot_be_recorded`. Not the owner or not ready: no test with that name; the `not_owner` race is asserted in `agent-services/src/worktree/ops.rs` (unit test around line 1921) and `workspace_not_ready` for merge in `ops_merge_tests.rs`, so this scenario's handoff-specific refusal has thin direct coverage (unchanged by this change).
- [x] 7.4 `openspec validate fix-post-compaction-continuation --strict` passes.

  Done: "Change 'fix-post-compaction-continuation' is valid".
