# Deviations

## DEV-1: The prompt/stop race is a small helper, not an inline `select!`
- Ref: tasks.md 4.1 and 4.2 (`finished_prompt_wins_over_a_simultaneous_stall`); design Decision 2
- Planned: the `biased;` `tokio::select!` with the prompt first stays inline in `execute_delegation_inner_unboxed`, and the arm body stays in place.
- Implemented: the `biased;` select (prompt first, stop second) lives in `prompt_or_stop` in `delegation/core.rs`. `execute_delegation_inner_unboxed` matches its `Result` (`Ok` = prompt result, `Err(StopCause)` = the former cancel arm body, unchanged in place and in order). `finished_prompt_wins_over_a_simultaneous_stall` is a unit test of that helper (`delegation::core::tests`), with ready futures on both sides, instead of an integration test in `delegation_loop_tests.rs`.
- Why: a prompt and a deadline that become ready in the same poll cannot be produced deterministically through the real delegate harness; a helper makes the ordering testable without timing.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The select is still `biased;` with the prompt first and the token is polled first inside the stop future; the arm body is unchanged in place. design.md Decision 2 and tasks.md 4.2 updated to name the helper and the unit test.

## DEV-2: The stall reason prints sub-second limits with decimals
- Ref: design Decision 1 (`StallReport` `Display`)
- Planned: `no delegate activity for 600s (wait_timeout_secs = 600); last event tool_call_start 600s ago`.
- Implemented: identical text for whole-second limits. A limit with a fractional part prints it (`0.3`), and the silent time is rounded to whole seconds from one second up, with one decimal below that.
- Why: the integration tests use sub-second limits (design Decision 6), which `as_secs()` would print as `0` and make the reason useless. Configured values (whole seconds) are unaffected.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Whole-second limits (every configured value) print exactly as the design and spec require (`wait_timeout_secs`, its value in seconds, last event and age). design.md Decision 1 updated.

## DEV-3: `stall_does_not_overwrite_a_terminal_delegation` tests a finished run, not a cleanup call
- Ref: tasks.md 5.3
- Planned: `timeout_cleanup_does_not_overwrite_terminal_delegation` becomes `stall_does_not_overwrite_a_terminal_delegation`.
- Implemented: renamed as planned. Its old body called `cleanup_timed_out_delegations`, which no longer exists, so the new test runs an `AlwaysOk` delegation to completion with the watchdog on, waits three limits, and asserts the status is still `complete` and that no `delegation_cancelled` event exists for it.
- Why: the function it exercised is removed; this is the equivalent guarantee for the remaining protocol (a finished run's watchdog is gone and cannot cancel or overwrite).
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The removed function cannot be exercised; the new test checks the equivalent guarantee of the one remaining protocol. tasks.md 5.3 updated.

## DEV-4: Test seams added for sub-second limits and shared helpers
- Ref: tasks.md 4.2; design Decision 6
- Planned: "the harness sets the field directly".
- Implemented: `DelegationOrchestrator::with_wait_timeout` (`#[cfg(test)]`, `pub(crate)`), `TestHarness::new_with_watchdog(members, workspace, settings, wait_timeout)` in `test_utils/delegation.rs`, and `delegation::handoff_tests` made `pub(crate)` with `request`, `wait_terminal`, `Terminal` and `Terminal::completed` widened to `pub(crate)` so the watchdog tests reuse them. The watchdog integration tests are in a `watchdog` submodule of `delegation_loop_tests.rs`.
- Why: the harness built its orchestrator from `Default::default()` settings and had no way to set the limit or `max_parallel`.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Test-only seams; they implement the design's "the harness sets the field directly". design.md Decision 6 updated.

## DEV-5: The documented delegation example in `configuration.md` shows 600
- Ref: tasks.md 2.1, 2.4
- Planned: update the examples that show `120`.
- Implemented: the `[agent.delegation]` example and the two quorum migration examples in `configuration.md` show `600`. `config/tests.rs` `documented_agent_delegation_example_loads` asserts `(600, 5, 5)` instead of `(120, 5, 5)`, and `crates/agent/src/api/fixtures/quorum/coder_delegate.toml` and the expected strings in `quorum_profiles_keep_their_runtime_shape` follow the `coder_delegate.toml` example (`2400` to `600`).
- Why: those tests load the documented examples and compare the quorum and agent forms, so they must change together.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Follows from the default change and the 2400 to 600 example change of Decision 5. tasks.md 2.4 updated.

## DEV-6: `with_wait_timeout` is compiled under the `test-support` feature too
- Ref: DEV-4; tasks.md 4.2
- Planned: a `#[cfg(test)]` test seam on `DelegationOrchestrator`.
- Implemented: `#[cfg(any(test, feature = "test-support"))]` with `allow(dead_code)` outside tests.
- Why: `test_utils` is compiled with the `test-support` feature in downstream crates (`querymt-agent` tests), where a `cfg(test)`-only method did not exist and the build failed.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. `pub(crate)` and test-support only, no public API. design.md Decision 6 updated.

## DEV-7: A real `shell` stall reports `snapshot_start`, not `tool_call_start`, as the last event
- Ref: specs/agent-delegation/spec.md "Reason names the limit and the last event"; tasks.md 6.3; design.md Decision 1 / proposal example
- Planned: a delegate cancelled after its `shell` call started and then stayed silent has a `reason` containing `wait_timeout_secs`, the value and `tool_call_start`.
- Implemented: nothing changed; the watchdog is as designed. In the live check (tasks.md "Manual check (6.3)") the reason was `no delegate activity for 30s (wait_timeout_secs = 30); last event snapshot_start 30s ago`. `begin_snapshot` emits `SnapshotStart` after `tool_call_start` for every tool call before the tool runs, also with no snapshot section configured, so the watchdog's last event is `snapshot_start` for a silent `shell` call. The limit, its value and the parent's outcome message behave as specified.
- Why: the spec/proposal example assumed `tool_call_start` is the last event of a running tool. Making the reason say `tool_call_start` would need the watchdog to ignore `snapshot_start` (a behaviour the design does not describe), so the code was not changed. 6.3 is left unticked.
- Contradicts a requirement or design decision: yes (the literal `tool_call_start` in the scenario)
- Status: accepted
- Ruling: accepted. The code follows the requirement ("the delegate's last event kind and how long ago it was") and design Decision 1 ("remember its `tag()`"): `snapshot_start` really was the child's last event (journal seq 67 `tool_call_start`, 68 `progress_recorded`, 69 `snapshot_start` policy `diff`, then 30 s of silence). The scenario's precondition (silent right after `tool_call_start`) is met by `reason_names_the_limit_and_last_event`, which emits a bare `ToolCallStart` and still passes; only the 6.3 manual-check wording assumed a real `shell` call produces that precondition. It cannot: every real tool call emits `progress_recorded` after `tool_call_start`, and `SnapshotStart` too unless the snapshot policy is `none` (the agent builder default is `diff`). Making the watchdog skip `snapshot_start` (or `progress_recorded`) would report an event that was not the last one, against the requirement, so the code stays. The proposal and design reason strings are format examples and stay. tasks.md 6.3 wording amended and ticked on the recorded evidence (confirmed in `/tmp/qmt-lab63/sessions.db` and `sessions2.db`); no new live run is needed because the watchdog did not change.
- Ruling (whole-change review): still accepted, with the wording made true. The scenario "Reason names the limit and the last event" said "after its `shell` tool call started and then stayed silent", a precondition a real `shell` call never produces (`tool_calls.rs` emits `progress_recorded` and, unless read-only or policy `none`, `snapshot_start` after `tool_call_start`). Its WHEN now reads "a delegate's last event was `tool_call_start` and it then stayed silent", which is what `reason_names_the_limit_and_last_event` exercises; the requirement text is unchanged. proposal.md (Accurate reporting) and design.md (Decision 1 and the sequence diagram) now say that a silent `shell` call names `snapshot_start`; `docs/docs/agent/delegation.md` and the CHANGELOG entry use the `snapshot_start` example. No code change.
