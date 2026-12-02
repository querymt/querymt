# Deviations

## DEV-1: Delegate dialog Enter test changes its expected model
- Ref: tasks.md 3.6 ("the delegate dialog's existing Enter test passes unchanged"); `src/ui/delegates.rs` test `enter_in_delegate_dialog_routes_the_delegate`
- Planned: the existing test passes unchanged.
- Implemented: the test still starts on the delegate's route `o3` and presses Down, Enter, but now expects `anthropic/claude-sonnet-4-5` instead of `google/gemini-2.5-pro`.
- Why: design D4.4 lists the current model once, in the recent group, and removes it from its provider group. `o3` is therefore no longer the last row of the OpenAI group, and the row below it is the first row of the first provider group. The behaviour the test guards (Enter routes the delegate, the session's own model request is not sent) is unchanged. design.md Risks already notes that delegate rows now start with the route.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: D4.4 lists the route once, in the recent group, so the row below it is the first provider group's first model; the guarded behaviour (Enter routes the delegate, no session model request) is unchanged. tasks.md 3.6 updated.

## DEV-2: Final search bonus constants and position step
- Ref: design D6; tasks.md 3.5
- Planned: `B1 = 15`, `B2 = 6` as starting values, `score * (100 + B1 - 2 * position) / 100`; task 3.5 fixes the final values and records them in D6.
- Implemented: `B1 = 10`, `B2 = 5`, position step 1: `score * (100 + B1 - position) / 100` (`MODE_BONUS`, `OTHER_MODE_BONUS` in `src/ui/model_picker.rs`). design.md D6 is updated with the values.
- Why: with the starting values the scenario "A loose recent match does not overtake" fails (`gpt5` scores 75 on `gpt-5` and 67 on `gemini-pro-t5`; 67 * 1.15 > 75, so `B1` must stay below 12). The step is 1 so that the current mode's bonus (10 down to 6) always exceeds another mode's (5), as the spec requires ("the current mode's first").
- Contradicts a requirement or design decision: no (task 3.5 asks for exactly this adjustment; the step change is a small addition)
- Status: superseded
- Superseded by the KISS revision: search ranks by match quality only; the bonus constants are removed (design D6, task 3.5).
- Ruling: Task 3.5 asks to fix the constants against the spec scenarios; B1 = 10, B2 = 5 with a step of 1 satisfy all three ranking scenarios and keep the current mode's bonus (10..6) above another mode's (5). design.md D6 records the values.

## DEV-3: Scenario "Highlight is in view when the picker opens" is tested without a row below the fold
- Ref: specs/model-picker/spec.md "Highlight is in view when the picker opens"; tasks.md 2.3 (`highlight_is_in_view_when_the_picker_opens`, delegate dialog rig)
- Planned: the delegate dialog's route is a row below the fold, with no recent models, and the list is scrolled to it after the first frame.
- Implemented: the scenario cannot arise as written. Under design D4 the current model (the delegate's route) is always the first row of the recent group, so it is never below the fold. The test `highlight_is_in_view_when_the_picker_opens` instead scrolls the list down, closes and reopens the picker, and asserts the highlighted row is in view and the list is back at the top (`reveal_cursor`); `picker_opens_on_the_current_model` and `the_current_model_is_in_view_when_the_picker_opens` assert the row is in view. It runs on the main window's picker rig, not the delegate dialog's.
- Why: see above. `reveal_cursor` is implemented as designed (D5) and exercised by that test.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Under D4 the highlighted row (route or previous model) is always within the recent group at the top, so the scenario holds trivially; the reveal is still exercised by reopening a scrolled list. tasks.md 2.3 updated. Later (review): the scenario is rewritten to the reopened, scrolled list the test exercises, and "Highlighted model disappears" also scrolls the returned row into view (`the_returned_highlight_is_in_view`).

## DEV-4: Scenario tests that go through the picker's API or the store instead of the full host
- Ref: tasks.md 3.2 (`recent_group_in_the_delegate_dialog`), 4.3 (`panel_pick_becomes_the_modes_model`), 5.2 and 5.3 (test locations)
- Planned: `recent_group_in_the_delegate_dialog` through the delegate dialog; `panel_pick_becomes_the_modes_model` with "a `QmtApp` over the same store shows it on Start in Plan mode"; the 5.x tests in the store's tests.
- Implemented: `recent_group_in_the_delegate_dialog` sets the same target (`mode: None`) and overrides (`set_overrides`) the dialog sets, on the picker of a main-window rig; the dialog's own wiring (route as chosen row, Enter routes the delegate, no mode list written) is covered by the existing `enter_in_delegate_dialog_routes_the_delegate` and the new `delegate_pick_is_not_a_modes_model` in `src/ui/delegates.rs`. `panel_pick_becomes_the_modes_model` reads `launch_model(agent, prefs.mode())` from the shared store, which is what the Start page reads (`QmtApp::start_model`, tested in `src/ui/start.rs` `mode_model_tests`); `QmtApp::store` is private to `ui`, so the quick tests cannot reach the app. The 5.2/5.3 tests live in `src/ui/mode_follow_tests.rs` (they drive `SessionPane::cycle_session_mode`, which is `pub(super)` to `ui`), and `pick_during_a_switch` and `a_failed_model_change_still_sends_the_waiting_one` in `src/session/open.rs` as planned.
- Why: reachability of the private pieces, and avoiding a second copy of the delegate rig.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Test placement and reach only; each scenario is still covered on the production path (picker API with the dialog's target/overrides, the store the Start page reads, SessionPane::cycle_session_mode on the fake RPC). tasks.md 4.3 and 5.3 updated.

## DEV-5: "Switch model with the mode" is in its own card, not beside the image-send row
- Ref: design D11
- Planned: a `simple_row` beside the image-send row of the General tab.
- Implemented: the image-send row is inside the collapsed "Advanced" disclosure, so the row is in a card of its own between the sidebar card and the quick-panel card, still on the General tab, built with `simple_row` and `kit::switch` and the same `Option<bool>` pattern.
- Why: the setting should be visible without opening "Advanced".
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Placement detail of D11 only; the label, help text, default and behaviour match the spec. design.md D11 updated.

## DEV-6: Verify of task 6.2 cannot pass as written
- Ref: tasks.md 6.2
- Planned: `openspec validate add-quick-session-panel --strict` passes and `rg -n "started elsewhere use" openspec/changes openspec/specs` finds nothing.
- Implemented: the three edits to `openspec/changes/add-quick-session-panel/specs/quick-panel/spec.md` are made. `openspec validate add-quick-session-panel --strict` exits 1 with the same warnings before and after the edits (long requirement text in "Quick chat" and "Compact conversation", a task-number warning, and an info about `session-transcript`), none from this change. `rg` finds the phrase only where tasks.md 6.2 quotes it. `openspec validate gpui-mode-models --strict` passes. Task 6.2 is left unticked for that reason.
- Why: pre-existing warnings of the other change, which strict mode treats as errors; the quotation in tasks.md.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The three edits are made; the strict failures of add-quick-session-panel are pre-existing (the "Quick chat" text was already 635 characters, over the 500 limit) and the phrase only remains as a quotation in this change's own tasks.md/deviations.md. tasks.md 6.2 Verify reworded and ticked.

## DEV-7: Setup's model list does not scroll to the highlight when its step is shown
- Ref: design D5 ("Hosts that draw `rows()` in their own scroller (setup, delegate dialog) get the same behaviour through `scroll_handle()`")
- Planned: the same reveal on opening in every host.
- Implemented: `reveal_cursor` is set by `open`, `clear_query` and a search change. The delegate dialog calls `clear_query` when it shows its list, so it reveals; setup never opens the picker (it only draws `rows()`), so it does not reveal when its step is shown. The highlight itself (default row, key, mouse) works there.
- Why: setup has no open event of its own and the highlight starts within the first rows (recent group) anyway.
- Contradicts a requirement or design decision: no
- Status: resolved
- Ruling: Setup did reveal on step changes already (setup_go calls clear_query, which sets reveal_cursor and setup tracks the picker's scroll handle). Added ModelPicker::restart_highlight, called from QmtApp::open_setup, so opening setup directly on the Model step also starts on the default row and scrolls it into view.

## DEV-8: The agent changes the session's model on every mode change
- Ref: specs/mode-models/spec.md "A session's model follows its mode" (scenarios "Mode without a model keeps the session's model", "Same model sends nothing"), "Mode changes from elsewhere do not switch the model" ("Agent reports a mode change"), "Setting to keep the model when the mode changes" ("Switch turned off"); design Non-Goals ("Any agent-side notion of a mode's model"); proposal Non-goals ("No agent, ACP or config change"); found by task 5.5's by-hand run.
- Planned: the agent has no notion of a mode's model, so a mode change leaves the session's model alone unless the app sends a model request.
- Implemented (agent, unchanged by this change): `SessionActor::commit_mode_transition` (`crates/agent-runtime/src/agent/session_actor.rs`) sets `effective_model` to the new mode's binding in `SessionControlState::mode_models` (persisted in `session_mode_model_bindings`) and emits `provider_changed` and a config snapshot. `load_control_state_from_store` binds the session's creation model to all three modes; `apply_model_binding` rebinds only the active mode. So every mode always has a binding, and a mode change always moves the model to it: the model last set in that mode in this session, else the creation model (the profile's model, since the app's launch sends `session/new` and then sets mode and model). Both `session/set_mode` and `session/set_config_option` `mode` reach the same `set_mode`. The app takes the model from the response's `configOptions` (`OpenSession::set_option` -> `SessionView::apply_config`), so it shows the agent's model. Observed in 5.5: `set_mode plan` moved a `deepseek-flash` session to `deepseek-chat`.
- Effect, for a session launched in Build on `inkling-2` from a profile whose model is `P`:
  - "Mode without a model keeps the session's model": the session ends on `P`, not `inkling-2` (the app sends nothing).
  - "Switch turned off": the session ends on `P`, or on the model last set in Plan in this session.
  - "Agent reports a mode change" (another client's mode change): the agent moves the model itself.
  - "Same model sends nothing": `follow_mode` compares with the model already moved to `P`, so it sends a model change back to `inkling-2`. The end state is right; the "no model change is sent" clause is not.
  - "Mode change fails": not affected (nothing is committed).
  - The scenarios where the app sends the model (switch, round trip, quick succession, running turn) end on the right model, after a short window on the agent's binding.
- Why: the agent gained per-session mode bindings that the plan did not know of. The app's tests use a fake RPC that does not move the model, so they pass.
- Contradicts a requirement or design decision: yes (before the user's decision)
- Status: superseded
- Superseded by the KISS revision: the app no longer accepts the agent's binding after a mode change it asked for. It always ends the session on its own target (the session's memory, the mode's pick, else the model before the change), the setting is removed, and the fake RPC moves the model as the agent does (design D7, tasks 5.1 and 5.4). Mode changes from elsewhere still show the agent's model. The ruling below is kept as history.
- Ruling: User's decision, option (a): accept the agent's behaviour and keep the app's code. specs/mode-models/spec.md now states that the agent may move the session to its own model for the new mode, that the app shows the model the agent reports and does not undo it, and that with no target, with the setting off, or for a mode change from elsewhere the app sends no model change of its own. Scenario "Mode without a model keeps the session's model" is renamed "Mode without a model sends no model change" (test `mode_without_a_model_sends_no_model_change`, tasks.md 5.3); "Same model sends nothing" applies when the agent reports the session on the target; "Switch turned off" and "Agent reports a mode change" end on the model the agent reports; requirements "Mode changes from elsewhere do not switch the model" and "Setting to keep the model when the mode changes" are renamed to "The app does not switch the model on mode changes from elsewhere" and "Setting to switch the model with the mode". design.md (Context, Non-Goals, D7, Risks), proposal.md (What Changes, Setting, Non-goals) and the CHANGELOG entry are aligned; the Settings help text was already true and is unchanged. The app's per-session memory stays (the user kept the code). Options that were offered: (a) accept the agent's behaviour: revise the four scenarios (a mode without history, or the switch off, ends on the agent's binding for that mode; mode changes from elsewhere follow the agent) and the design's Non-Goal, and drop the app's per-session memory where it duplicates the agent's bindings; (b) keep the spec's outcome in the app: after a confirmed mode change the app sends a model request back to the model the session had before, when the mode has no target or the setting is off (revise the "no model change is sent" clauses to "the session stays on `inkling-2`"), with a fake-RPC test that moves the model on a mode change; mode changes from elsewhere stay as the agent makes them unless the app also restores those; (c) change the agent so a mode with no binding of its own keeps the current model (out of this change's scope, needs its own change), and defer the affected scenarios to it.

## DEV-9: The web target is checked with the nightly toolchain
- Ref: tasks.md 7.1 (`cargo check -p querymt-gpui --target wasm32-unknown-unknown`)
- Planned: the check runs with the default toolchain.
- Implemented: the default (stable) toolchain stops in the dependency `wasm_thread 0.3.3` (`#![feature(stdarch_wasm_atomic_wait)]`, E0554), before reaching this crate. `cargo +nightly check -p querymt-gpui --target wasm32-unknown-unknown` finishes without error (the wasm32 target was added to the nightly toolchain with `rustup target add`). `cargo tree -i querymt-gpui --workspace --depth 1` lists only `querymt-gpui` itself.
- Why: the failure is in a dependency, independent of this change.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: The stable failure is the dependency's nightly feature gate, which the project already handles: `web/build.sh` builds with `RUSTC_BOOTSTRAP=1` (knowledge/development.md, "Web build"). `RUSTC_BOOTSTRAP=1 cargo check -p querymt-gpui --target wasm32-unknown-unknown` passes on the pinned stable toolchain, as does the coder's `+nightly` run. tasks.md 7.1 Verify now names the documented command.

## DEV-10: First-implementation store/UI tests dropped with the behaviour they covered
- Ref: tasks.md 5.2-5.4; `src/ui/mode_follow_tests.rs`
- Planned: tasks.md names `mode_without_a_model_sends_no_model_change` and `same_model_sends_nothing` for removal; the other first-implementation tests are not named.
- Implemented: also removed `switch_turned_off_keeps_the_model` (the setting is gone), `without_a_target_the_agents_model_stays` and `the_apps_target_replaces_the_agents_model` (the app now always sends its target; covered by `mode_change_switches_the_model` and `mode_without_a_model_keeps_the_sessions_model` with the fake agent moving the model), `a_queued_model_does_not_follow_into_another_mode` (`WantedModel::mode` is gone; covered by `pick_during_a_model_switch` and `round_trip_before_the_model_change_is_confirmed`), and `a_refused_model_is_not_remembered`. The last one tested that a refused model is not remembered for the mode while a model change is pending; under design D7/task 5.3 `leave_mode` writes the intended model (the refused pick included) even with a model change pending, so a session that returns to that mode is asked for it again. The scenario "Round trip before the model change is confirmed" needs that write.
- Why: the behaviours they tested are no longer specified (or are replaced by the rework).
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: Each removed test covers behaviour the revision removes (the setting, the agent's model standing, `WantedModel::mode`, not remembering a refused pick); D7 has `leave_mode` write the intended model with a change pending. Every scenario test named in tasks.md 1.x-6.x exists and passes. tasks.md needs no change: its Verify lines name what must exist, not an exhaustive removal list. A refused change does not leave a stale intended model: `model_inflight` is cleared on every completion of a model request and `model_wanted` is taken by `send_model_wanted`.

## DEV-11: The busy model control is also enforced in the store and on Cmd+M
- Ref: tasks.md 5.5; design D7
- Planned: the composer's model pill and the quick panel's header label do not open the picker or accept a pick, and `swap_model` returns early.
- Implemented: as planned, and in addition `AgentsStore::set_session_option` ignores a `model` change while a mode change is pending (`AgentsStore::mode_change_pending`) and the main window's `open_model_picker` and the quick panel's `open_model_picker` do not open a session's picker then (keyboard route Cmd/Ctrl+M). `pick_during_a_mode_change` drives the store path (`SessionPane::cycle_session_mode`, then `set_session_option`); `the_model_is_busy_while_the_mode_is_pending` (`src/quick/tests.rs`) covers the quick panel's header.
- Why: a pick can also arrive by the keyboard or a slash command; a guard in the one function every pick passes keeps the invariant that a pick belongs to the confirmed mode.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: It enforces the spec's "No pick while a mode change is unconfirmed" on every route. It does not block the app's own switch: `follow_mode` calls `apply_session_model` -> `OpenSession::set_option` directly, not `set_session_option`, and the mode option leaves `pending_options` before `ModeChanged` is emitted. The predicate now lives on `SessionView::mode_change_pending` (the store's method delegates) so `OpenSession` can use it too. design.md D7 already lists the busy control; no change to tasks.md needed.

