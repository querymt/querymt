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
