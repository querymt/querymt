# Tasks

Each spec scenario has one test. No test waits for whole seconds of real time (design Decision 6).

## 1. Cancellation reason on the wire

- [x] 1.1 In `crates/agent-protocol-types/src/events.rs`, add `#[serde(default, skip_serializing_if = "Option::is_none")] reason: Option<String>` to `AgentEventKind::DelegationCancelled`, with a doc comment. Update every constructor across the workspace to pass `reason: None`, and every pattern that doesn't need the reason to `{ delegation_id, .. }` (`cargo check -p querymt-agent-runtime --features remote,oauth,plugin-loaders,api`, `cargo check -p querymt-agent-services`, `cargo check -p querymt-agent-session-core`). Add `delegation_cancelled_without_reason_omits_field` and `delegation_cancelled_reason_round_trips`; verify with `cargo t-protocol -E 'test(/delegation_cancelled_/)'`.
- [x] 1.2 Keep querymt-gpui building against the changed event (`cargo t-gpui --no-run`, `cargo cl-gpui`); no UI change.
- [x] 1.3 `cargo fmt -p querymt-agent-protocol-types -- --check` and `cargo cl-protocol`.

## 2. Configuration

- [x] 2.1 Raise the default of `wait_timeout_secs` to 600 in `crates/agent-runtime/src/config/delegates.rs` `DelegationSettings::default()` and in `config/quorum.rs` `default_delegation_wait_timeout_secs`. Rewrite the field's doc comment (also its JsonSchema description) as in design Decision 5. Update `config/tests.rs`: covers agent-configuration / Delegation settings default when omitted (`delegation_settings_default_when_omitted`), / Invalid delegation settings are rejected (keeps passing), / Deprecated quorum wait timeout keeps mapping (`deprecated_quorum_wait_timeout_keeps_mapping`). Verify with `cargo t-runtime -E 'test(/delegation_settings_|wait_timeout_|quorum/)'`.
- [x] 2.2 In `delegation/core.rs`, replace `DelegationOrchestratorConfig::wait_timeout_secs` with a documented `wait_timeout: Option<Duration>`. `DelegationOrchestratorConfig::new` maps `0` to `None` and caps other values at a `MAX_WAIT_TIMEOUT` constant of one year. Update `test_orchestrator_config_defaults` and add `zero_wait_timeout_is_none` and `huge_wait_timeout_is_capped`. Verify with `cargo t-runtime -E 'test(/orchestrator_config|wait_timeout_is_/)'`.
- [x] 2.3 Change `wait_timeout_secs = 2400` to `600` in `crates/agent/examples/confs/coder_delegate.toml` and `coder_team.toml`. Verify the embedded-example load tests with `cargo t-agent -E 'test(/quorum_profiles_keep_their_runtime_shape|standard_embedded_profile_catalog_lists_and_loads_profiles/)'` and `cargo t-runtime -E 'test(/example_profiles_keep_workspace_disabled/)'` (the earlier filter `/example|confs/` matched none of them).
- [x] 2.4 Update the docs:
  - `docs/docs/agent/configuration.md`: the `wait_timeout_secs` row (new meaning, default 600, both policies, pause while waiting for the user), the examples that show `120` (they and the quorum migration examples show `600`, with `documented_agent_delegation_example_loads`, `crates/agent/src/api/fixtures/quorum/coder_delegate.toml` and `quorum_profiles_keep_their_runtime_shape` following, DEV-5), and the quorum mapping table if it states the default;
  - `docs/docs/agent/delegation.md`: the config example and a short "Stalled delegates" section;
  - `crates/agent-runtime/knowledge/config.md` and `knowledge/delegation.md`: the default and the paragraph that describes the `all` path's timer.

  Verify with `rg -n 'window restarts|no-progress|wait_timeout_secs = 120|wait_timeout_secs.*\(120\)' docs crates/agent-runtime/knowledge` returning nothing.
- [x] 2.5 `cargo fmt -p querymt-agent-runtime -- --check`, `cargo cl-runtime`.

## 3. Watchdog

- [x] 3.1 Add `crates/agent-runtime/src/delegation/watchdog.rs` with `pub(crate) async fn stalled` and `StallReport` (design Decision 1): `BroadcastStream` filtered to the child session, then `StreamExt::timeout`. On `Elapsed`, skip when the pending-question map has an entry for the child or the last child event was `PermissionRequested` or `ElicitationRequested`. Stay pending when the stream ends. Unit tests on a paused clock with a real `broadcast` channel:
  - agent-delegation / Busy delegate outlives the limit (`busy_delegate_outlives_the_limit`);
  - / Tool progress keeps a long call alive (`tool_progress_keeps_a_long_call_alive`);
  - / Silent long tool call is cancelled (`silent_long_tool_call_is_cancelled`);
  - / Unanswered permission request (`unanswered_permission_request`, via the pending map, including the restart after the answer);
  - / Unanswered question (`unanswered_question`, with no map, as for a remote delegate);
  - plus `other_sessions_do_not_reset_the_clock`, `lag_counts_as_activity` and `closed_fanout_never_reports`.

  Verify `cargo t-runtime -E 'test(/watchdog::/)'`.
- [x] 3.2 Implement `Display` for `StallReport` in the two forms of design Decision 1, using `AgentEventKind::tag()`. Unit tests `stall_reason_names_the_limit_and_last_event` and `stall_reason_without_any_event`. Verify with `cargo t-runtime -E 'test(/stall_reason_/)'`.
- [x] 3.3 `cargo fmt -p querymt-agent-runtime -- --check`, `cargo cl-runtime`.

## 4. Orchestrator cancels stalled delegates

- [x] 4.1 In `execute_delegation_inner_unboxed` (`delegation/core.rs`), subscribe to the fanout immediately before the prompt is sent, and pass the delegate's pending map (`target.as_local()`, `None` for remote delegates). Replace the cancel arm's condition with the stop future of design Decision 2 (`StopCause`, token polled first; with `wait_timeout = None` it waits only for the token), and make the select `biased;` with the prompt first. The arm body stays in place: it passes `cause.reason()` to `DelegationCancelled`, logs a failed child cancel instead of discarding it, and logs a stall once at `warn` with `tracing` fields. Reword the comment on `DelegationCancellation::resolve_if_cancelled` (design Decision 4). Verify `cargo check -p querymt-agent-runtime --features remote,oauth,plugin-loaders,api`.
- [x] 4.2 Integration tests in `crates/agent-runtime/src/agent/delegation_loop_tests.rs`, using the `test_utils/delegation.rs` harness with a scripted delegate and `wait_timeout` set as a `Duration` on the orchestrator config:
  - agent-delegation / Silent delegate is cancelled (`silent_delegate_is_cancelled_and_keeps_worktree`, asserting status `cancelled` and that an isolated worktree remains);
  - / Watchdog turned off (`watchdog_turned_off`);
  - / Reason names the limit and the last event (`reason_names_the_limit_and_last_event`, asserting the durable `delegation_cancelled` event's `reason` and the parent's outcome message);
  - / User cancellation has no reason (`user_cancellation_has_no_reason`);
  - / Queued delegation is not charged for its queue time (`queued_delegation_is_not_charged_for_its_queue_time`, `max_parallel = 1`);
  - / One stalled delegation in a batch (`one_stalled_delegation_in_a_batch`);
  - plus `finished_prompt_wins_over_a_simultaneous_stall`, a unit test of the `prompt_or_stop` helper in `delegation::core::tests` (DEV-1).

  Verify `cargo t-runtime -E 'test(/silent_delegate_|watchdog_turned_off|reason_names_|user_cancellation_has_no_reason|queued_delegation_is_not_charged|one_stalled_delegation|finished_prompt_wins/)'`.
- [x] 4.3 `cargo fmt -p querymt-agent-runtime -- --check`, `cargo cl-runtime`.

## 5. Parent wait loop without its own timer

- [x] 5.1 In `crates/agent-runtime/src/agent/execution/wait.rs`, remove the `sleep`, its arm and reset logic and their comments, and `cleanup_timed_out_delegations` with its re-export in `execution/mod.rs`. Add `reason: Option<String>` to `WaitEventOutcome::Cancelled`, fill it in `match_wait_event`, and print it in `format_wait_outcome` and `format_wait_all_item`. Use `outcome_id` where the two loops and `reconcile_suspended_delegations` repeat its match. Verify `cargo check -p querymt-agent-runtime --features remote,oauth,plugin-loaders,api`.
- [x] 5.2 Remove `AgentConfig::delegation_wait_timeout_secs` and `AgentConfig::delegation_cancel_grace_secs` (`agent_config.rs`), their builder fields, `with_delegation_wait_timeout_secs` and `with_delegation_cancel_grace_secs` (`agent_config_builder.rs`), and the calls in `delegation/root.rs` and `delegation/member.rs`. Afterwards `rg -n 'delegation_cancel_grace_secs|delegation_wait_timeout_secs' crates` shows only the `[quorum]` key, its mapping in `api/agent.rs`, its fixtures and `config/tests.rs`. Verify `cargo check -p querymt-agent --features dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote`.
- [x] 5.3 Rewrite the tests that relied on the timer. They keep their recovery, duplicate and reopen assertions and take a `DelegationCancelled` event, with a reason, from the orchestrator or a synthetic emit instead of a timeout:
  - in `wait.rs`: `delayed_durable_recovery_preserves_cancellation_and_inactivity_timeout`, `live_all_progress_resets_inactivity_while_recovery_is_pending`, `duplicate_live_and_recovered_outcomes_do_not_renew_all_inactivity`, `persistent_recovery_errors_keep_cancel_timeout_and_pending_ids`; rename each so the name no longer mentions a timeout or inactivity;
  - in `delegation_loop_tests.rs`: `wait_timeout_cancellation_resolves_child_and_preserves_reopen` becomes a watchdog cancellation; `timeout_cleanup_does_not_overwrite_terminal_delegation` becomes `stall_does_not_overwrite_a_terminal_delegation`, which runs a delegation to completion with the watchdog on and asserts that silence past the limit leaves it `complete` with no `delegation_cancelled` event (DEV-3); `timeout_cleanup_cancels_requested_delegation_before_it_can_start` is removed, because nothing cancels a `requested` delegation after this change (proposal, Non-goals).
- [x] 5.4 Add the wait tests: agent-delegation / Stalled delegate under wait policy any (`stalled_delegate_under_wait_policy_any`), / Stalled delegate that is not being waited for (`stalled_delegate_that_is_not_being_waited_for`, via steering suspension then reconciliation), / Waiting does not cancel an active delegate (`waiting_does_not_cancel_an_active_delegate`), / Watchdog adds nothing to model context (`watchdog_adds_nothing_to_model_context`, asserting the parent history holds only the completion message and the mock provider saw no extra request), and `recovered_cancellation_keeps_reason` (the journal-only path prints the same reason). Verify `cargo t-runtime -E 'test(/wait::|delegation_loop_tests::/)'`.
- [x] 5.5 `cargo fmt -p querymt-agent-runtime -- --check`, `cargo cl-runtime`.

## 6. Changelog and integration

- [x] 6.1 Add CHANGELOG.md "Unreleased" entries:
  - **BREAKING** `[agent.delegation] wait_timeout_secs` is now a per-delegation silence limit under both wait policies, default 600 (was 120);
  - `delegation_cancelled.reason`;
  - **BREAKING** removal of `AgentConfigBuilder::with_delegation_wait_timeout_secs` and `with_delegation_cancel_grace_secs`;
  - the known limit for a delegation nobody claims;
  - the migration advice for budgets like `2400`, and the querymt-desktop follow-up note.

  Verify by reading the rendered section.
- [x] 6.2 Downstream builds and tests: `cargo t-agent -E 'test(/delegat/)'`, `cargo t-agent --no-run`, `cargo cl-agent`, `cargo check -p querymt-agent-py` (with `PYO3_PYTHON` set), `cargo check -p querymt-mobile-ffi`, `cargo t-gpui --no-run`.
- [ ] 6.3 Manual check with `crates/agent/examples/confs/coder_delegate.toml` and `wait_timeout_secs = 30`: a delegate that streams a long answer for over a minute is not cancelled; one told to run `sleep 90` is cancelled with a reason naming `wait_timeout_secs` and `tool_call_start`, visible in the parent's outcome message. Record the session ids in the change notes.
- [x] 6.4 `openspec validate watch-delegate-activity --strict` passes.

## Workflow follow-up

- Possible follow-ups, only if needed: a separate operation limit for long silent tools, mirroring remote pending questions to the orchestrator's node, and recording the effective delegation settings with the session.
- Report the querymt-desktop follow-up: optionally show `delegation_cancelled.reason`.
- Archive the change after review.
