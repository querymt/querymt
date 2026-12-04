# Deviations

## DEV-1: `history_sync_fails_on_a_working_attachment` uses a test-only failure seam
- Ref: tasks.md 1.3
- Planned: keep the attachment installed and make the owner fail the history request, then assert `attached` and `history.stale` `true`.
- Implemented: a `#[cfg(test)]` task-local `FAIL_HISTORY_SYNC` in `remote_connect.rs`, checked at the top of `sync_remote_for_load`. While a test scopes it, every history sync of the load fails with a `ConnectionClosed` transport failure (the call is counted). The test runs a real `session/load` through `RestartingOwner`: the first sync fails, the attachment is replaced (the owner actor is alive and published), the second sync fails again, and the load is served from the local copy with the replacement installed.
- Why: the owner's real history request cannot be made to fail on an installed attachment without this seam. A failed `open` on a reused attachment makes the engine replace the attachment, a fresh attachment's sync step does not send a request, and a replacement that fails is a `Connect` error (detached), not a stale history. The seam is compiled only in tests, like `STALL_DIRECTORY_LOOKUP`.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The seam is `#[cfg(test)]` only, follows the existing `STALL_DIRECTORY_LOOKUP` pattern, and the test still runs a real `session/load` through `RestartingOwner` and asserts `attached` with `history.stale` `true`. tasks.md 1.3 now names the seam.

## DEV-2: the moved `SessionConfigProjection` brings two new tests, so the `config` test count grows
- Ref: tasks.md 2.1
- Planned: `cargo t-runtime -E 'test(/config/)'` passes before and after with the same test count.
- Implemented: baseline 287 tests, all passing. `SessionConfigProjection` had no tests of its own to move (the translator tests that exercise it stay in `acp/shared.rs`), so the new module `session/config_projection.rs` has two small unit tests (`partial_projection_has_no_snapshot`, `complete_projection_holds_the_last_values`), and the filter matches them as well, together with the new `detached_load_without_recorded_configuration` (290 after).
- Why: the "no partial snapshot" rule is what the detached load relies on, and it had no direct test.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Rechecked: 287 passed before (tracked changes stashed), 290 passed after; the three extra tests are new, none was lost. design.md Decision 3 and the "Projection move" risk, and tasks.md 2.1, now say the projection had no tests of its own and the count grows only by the new ones.

## DEV-3: `attach_after_the_owner_is_back` clears the connect cooldown instead of waiting
- Ref: tasks.md 2.3
- Planned: no mention of the cooldown.
- Implemented: the test loads the session detached (which starts a cooldown), restarts the owner, then empties `remote_connect_cooldowns` before it sends `_querymt/remote/attachSession`, so the test does not sleep out the explicit-reconnect cooldown (up to 2 s).
- Why: keep the test fast and deterministic; the cooldown itself is covered by existing tests and by `load_during_a_connect_cooldown_reports_when_to_retry`.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The scenario is about the attach result once the owner answers again, not about the cooldown; the cooldown is covered elsewhere. tasks.md 2.3 records it.

## DEV-4: `remote_link_*` tests live in the `undo_tests` module of `session.rs`
- Ref: tasks.md 3.1
- Planned: pure tests `remote_link_*` next to `RemoteLink::parse`.
- Implemented: the four tests sit next to the existing `read_only_access_is_parsed_from_a_load` test, which is in the `undo_tests` module of `crates/querymt-gpui/src/session.rs` (the only test module of that file that parses `_meta`). Their ids are `session::undo_tests::remote_link_*`; the verify filter `test(/remote_link_/)` matches them.
- Why: follows the file's existing layout instead of adding a test module for four tests.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Placement only; the verify filter matches. tasks.md 3.1 records it.

## DEV-5: the notice text is asserted through a pure function, not through the rendered text
- Ref: tasks.md 4.1, 4.2, 4.4
- Planned: `VisualTestContext` tests asserting the notice text.
- Implemented: the `detached_tests` module in `ui/session_view.rs` drives a real `SessionPane` in a test window. The notice row is found with `debug_bounds("session-detached")`, the button by its accessible name (`Reconnect to {node}`), and clicks and key presses go through the window. The notice string is read from `detached_notice_text(&RemoteLink)`, the function the renderer calls, because the kit's label queries match accessible names, not rendered text.
- Why: the test window offers no query for the text content of a plain `div`.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The renderer passes exactly `detached_notice_text(link)` to the row, and the row's presence is checked through `debug_bounds`, so the rendered text is the asserted text. tasks.md 4.1 describes the tests as they are.

## DEV-6: the "again within 30 seconds" and "agent's cooldown" gates are also tested with an injected clock
- Ref: tasks.md 4.4
- Planned: `window_activated_again_within_30_seconds` and `window_activated_during_the_agents_cooldown` drive the window activation.
- Implemented: the four named tests do call `activate_window` and reach `reconnect(Automatic)` through the pane's `observe_window_activation`. A second `activate_window` on an already active window may not fire the observer, so the "again within 30 s" test could pass without exercising the gate. `automatic_reconnects_are_spaced_by_the_injected_clock` (in `store/open_tests.rs`, module `detached`) covers the gate through `OpenSession::reconnect_at(origin, now, cx)`: it sends at 31 s, nothing 10 s later, one again 30 s later. The cooldown test sets `loaded_at` 40 s in the past with a `retry_after` of 60 s.
- Why: a test window cannot toggle the platform's active state back and forth.
- Contradicts a requirement or design decision: no
- Status: resolved
- Ruling: resolved. The test platform deactivates the previously active window when another one is activated (`TestPlatform::set_active_window`), so the window activation can be toggled. The rig got `activate_elsewhere` (opens and activates a second window), and `window_activated_again_within_30_seconds` now leaves and comes back, so its second activation reaches the observer. Checked by mutation: with the 30 s gate made to ignore the last attempt, the test fails. `automatic_reconnects_are_spaced_by_the_injected_clock` stays as the injected-clock test the task asks for; `window_activated_during_the_agents_cooldown` runs on the first activation, which does fire the observer.

## DEV-7: `reload_of_a_detached_session_keeps_the_controls` passes without the empty-list skip
- Ref: tasks.md 3.2, design.md Decision 6
- Planned: the test proves that skipping `apply_config` for an empty `configOptions` list keeps the controls.
- Implemented: the skip is in `SessionView::after_load`, and the test (`session/view_tests.rs`) checks mode `plan`, model `m1` and the option list after a load with `configOptions: []`. With the skip removed, the same test also passes: the core's `merge_config_options` already keeps existing ids on an empty list, so the skip is a guard, and this test does not discriminate it.
- Why: found by removing the skip while checking the test. No other path that blanks the controls on an empty list was found.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Rechecked `SessionView::apply_config`: with `[]` it sends an empty `config_options` input, which the core merge ignores, and `select_from(&[])` changes nothing, so no test of the view can tell the guard apart today. The test checks the spec scenario's behaviour, which is the requirement; the guard implements design Decision 6 and keeps the rule independent of the core's merge. tasks.md 3.2 records this.
