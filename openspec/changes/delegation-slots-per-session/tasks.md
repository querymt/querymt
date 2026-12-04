# Tasks

Shorthands: `$RT` = `-p querymt-agent-runtime --lib --tests --features remote,oauth,plugin-loaders,api` (same as `cargo t-runtime`). `cargo nextest --version` reported 0.9.136 at proposal time; re-check once before the first run.

This change overlaps `adopt-acp-subagents-cursors-usage` task 4.6, which edits `AcpLiveEventTranslator::subagent_updates` and `SessionLoadSnapshot`. Whichever lands second rebases; this change does not read `querymt/session/delegationUpdate` or `delegationUpdates` on the client.

## 1. Per-session delegation slots (runtime)

- [ ] 1.1 In `crates/agent-runtime/src/delegation/core.rs`, add `DelegationSlots` (design D1): a map from parent session id to `Arc<tokio::sync::Semaphore>` plus the configured size, with `for_session` and `release_if_idle`. Replace `DelegationOrchestrator::max_parallel` with it. The spawned task in `handle_envelope` acquires from `slots.for_session(&parent_session_id)` at the same point as today (inside `delegation.queue_wait`), and holds a drop guard that calls `release_if_idle` after the permit drops, including on the queue-closed and panic paths. Update the test that takes a permit directly (`max_parallel.clone().acquire_owned()` near the `DelegationRequested { tool_call_id: None, .. }` test) to use `slots.for_session(..)`. Unit tests: `slots_are_created_per_session`, `idle_slots_are_released`, `slots_in_use_are_kept`. Verify with `cargo nextest run $RT -E 'test(/slots_/)'`.
- [ ] 1.2 Add scenario tests in `crates/agent-runtime/src/agent/delegation_loop_tests.rs` with the existing `settings(max_parallel)` helper and `PauseBeforeLlmCall` delegates. They cover:
  - agent-delegation / Delegations of different sessions run at the same time (`delegations_of_different_sessions_run_at_the_same_time`);
  - / A session's second delegation waits for its first (`a_sessions_second_delegation_waits_for_its_first`);
  - / A waiting session is not held up by another session's delegations (`a_waiting_session_is_not_held_up_by_another_sessions_delegations`).

  Each asserts child-session creation order through the production orchestrator. Verify with `cargo nextest run $RT -E 'test(/different_sessions_run|second_delegation_waits|not_held_up_by_another/)'`.
- [ ] 1.3 Keep the existing queue and watchdog tests passing unchanged: `queued_delegation_shows_its_wait` (`delegation/startup_span_tests.rs`) and the spec scenario agent-delegation / Queued delegation is not charged for its queue time. Verify with `cargo nextest run $RT -E 'test(/queued_delegation|queue_time/)'`.
- [ ] 1.4 Config docs and a scenario test. Reword the doc comments (and so the JsonSchema descriptions) of `DelegationSettings::max_parallel` (`config/delegates.rs`) and `QuorumSettings::max_parallel_delegations` (`config/quorum.rs`) to "Delegations one parent session may run at once". Add `deprecated_quorum_parallel_limit_applies_per_session` (two sessions of a `[quorum]` runtime with `max_parallel_delegations = 1` both execute at once), covering agent-configuration / Deprecated quorum parallel limit applies per session. Keep agent-configuration / Delegation settings accept valid values and / Zero parallel delegations is rejected passing. Verify with `cargo nextest run $RT -E 'test(/delegation_settings_|parallel/)'`.
- [ ] 1.5 Docs: in `docs/docs/agent/configuration.md` (the `max_parallel` row and quorum mapping table), `docs/docs/agent/delegation.md` (a short "Parallel delegations" paragraph: per parent session, nested delegates have their own slots, queued delegations show as queued in clients) and `crates/agent-runtime/knowledge/config.md` plus `knowledge/delegation.md`, state that the limit is per parent session. In `crates/agent/examples/confs/coder_team.toml`, reword the `max_parallel = 2` comment to say "per orchestrator session". Add a **BREAKING** CHANGELOG entry under Unreleased. Verify with `rg -n "max_parallel" docs crates/agent-runtime/knowledge` (every hit says per session) and `cargo t-agent -E 'test(/standard_embedded_profile_catalog_lists_and_loads_profiles|quorum_profiles_keep_their_runtime_shape/)'`.
- [ ] 1.6 `cargo fmt -p querymt-agent-runtime -- --check`, `cargo cl-runtime`, then the full `cargo t-runtime`.

## 2. Pre-child delegation stage on the wire

- [ ] 2.1 In `crates/agent-protocol-types/src/session/load_snapshot.rs`, add `delegate_tool_call_updates: Vec<SessionUpdate>` to `SessionLoadSnapshot` (`#[serde(default)]`, serialized `delegateToolCallUpdates`, doc comment as in design D3). Fix every constructor (`cargo check $RT`, `cargo check -p querymt-agent --features dashboard-server`, `cargo check -p querymt-mobile-ffi --all-targets`). Add `snapshot_without_delegate_tool_call_updates_decodes`; verify with `cargo t-protocol -E 'test(/delegate_tool_call_updates/)'`.
- [ ] 2.2 In `crates/agent-runtime/src/acp/shared.rs`, add `delegate_tool_call_update(snapshot) -> Option<SessionUpdate>` (design D2): only for snapshots with a `tool_call_id`, no child, not finished, and stage `queued` or `executing`, carrying only `_meta.querymt.delegation { delegationId, stage }`. In `AcpLiveEventTranslator::subagent_updates`, send it when the stage differs from the last one sent for that delegation, and only when `capabilities.subagents`. Clear that per-delegation memory in `forget_session`. Tests in `acp/subagent_updates_tests.rs`:
  - agent-delegation / Queued delegation is reported on its tool call (`queued_delegation_is_reported_on_its_tool_call`);
  - / Slot acquired is reported before the child exists (`slot_acquired_is_reported_before_the_child_exists`, asserting it comes before the child's `subagent_update`);
  - / Client without the subagents capability gets no delegation stage (`client_without_the_subagents_capability_gets_no_delegation_stage`);
  - plus `repeated_stage_is_sent_once`.

  Verify with `cargo nextest run $RT -E 'test(/subagent_updates_tests::/)'`.
- [ ] 2.3 Announcement fix (design D4): add `referenced_tool_calls` to the translator. Send the `session` reference whenever the snapshot has a child and a `tool_call_id` not yet referenced, independent of `announced_children`. Clear it in `forget_session`. Test agent-delegation / Child announced before the tool call id is known (`child_announced_before_the_tool_call_id_is_known`): feed a fork without tool call id, then an event with one, and assert exactly one reference. Keep agent-delegation / Tool call gains a session reference passing. Verify with `cargo nextest run $RT -E 'test(/tool_call_id_is_known|gains_a_session_reference/)'`.
- [ ] 2.4 In `crates/agent-runtime/src/session/load_snapshot.rs`, fill `delegate_tool_call_updates` from the merged delegation updates with `delegate_tool_call_update` (design D3). Tests in `acp/session_load_snapshot_tests.rs`:
  - agent-delegation / Snapshot shows a queued delegation (`snapshot_shows_a_queued_delegation`, with a live delegation held in the queue by `max_parallel = 1`);
  - / Snapshot omits delegations that have a child (`snapshot_omits_delegations_that_have_a_child`).

  Verify with `cargo nextest run $RT -E 'test(/snapshot_shows_a_queued_delegation|snapshot_omits_delegations_that_have_a_child/)'`.
- [ ] 2.5 Update `docs/docs/agent/delegation.md` and `docs/docs/agent/api_reference.md` with `_meta.querymt.delegation` and `delegateToolCallUpdates`, and add a CHANGELOG line (additive). Verify `rg -n "delegateToolCallUpdates" docs` finds both pages.
- [ ] 2.6 `cargo fmt -p querymt-agent-runtime -p querymt-agent-protocol-types -- --check`, `cargo cl-runtime`, `cargo cl-protocol`, the full `cargo t-runtime` and `cargo t-protocol`.

## 3. Session core: stage and deferred links

- [ ] 3.1 Add `delegation_stage: Option<String>` to `ToolCallEntry` (`crates/agent-session-core/src/entry.rs`; typeshare, `#[serde(default, skip_serializing_if = "Option::is_none")]`, doc comment). Set it in `updates.rs` `tool_call_update` from `_meta.querymt.delegation.stage`. Keep it in `tool_call` like `child_session_id`. Clear it in `link_child_session` and when status becomes `failed`. Leave `SCHEMA_VERSION` at 2. Tests in `crates/agent-session-core/tests/subagents.rs`:
  - session-view-state / Tool call holds a queued stage (`tool_call_holds_a_queued_stage`);
  - / Linking a child clears the stage (`linking_a_child_clears_the_stage`);
  - / Failed delegate call clears the stage (`failed_delegate_call_clears_the_stage`).

  Verify with `cargo nextest run -p querymt-agent-session-core -E 'test(/queued_stage|clears_the_stage/)'`.
- [ ] 3.2 In `snapshot.rs`, decode `delegateToolCallUpdates` (missing key = empty; a bad entry is reported and skipped like `subagentUpdates`) and apply it after the replay through `apply_update`. Test session-view-state / Snapshot restores a queued stage (`snapshot_restores_a_queued_stage`). Verify with `cargo nextest run -p querymt-agent-session-core -E 'test(/snapshot_restores_a_queued_stage|snapshot_without_/)'`.
- [ ] 3.3 Deferred links (design D5): keep summary `child_sessions` links and `delegateToolCallUpdates` whose tool call is not in the store, and apply them in `history.rs` `history_page` after `store.prepend`. Tests in `tests/history_pages.rs`:
  - session-view-state / Older page links a delegate tool call (`older_page_links_a_delegate_tool_call`);
  - / Older page restores a pending stage (`older_page_restores_a_pending_stage`).

  Keep session-view-state / Older page is prepended passing. Verify with `cargo nextest run -p querymt-agent-session-core -E 'test(/older_page_/)'`.
- [ ] 3.4 Live and load agreement. Extend the generator (`crates/agent-session-core/src/testing.rs`) with a delegation that stays queued, and add `pending_stage_agrees_live_and_after_a_load` next to `delegations_agree_live_and_after_a_load` in `crates/agent-runtime/src/acp/session_core_conformance.rs`. This covers session-view-state / Pending stage agrees live and after a load. If the generator change moves the committed golden traces, regenerate them with the existing tool and review the diff. Verify with `cargo nextest run $RT -E 'test(/agree_live_and_after_a_load/)'` and `cargo nextest run -p querymt-agent-session-core -E 'test(/golden_traces/)'`.
- [ ] 3.5 `cargo fmt -p querymt-agent-session-core -- --check`, `cargo clippy -p querymt-agent-session-core --all-targets -- -D warnings`, full `cargo nextest run -p querymt-agent-session-core`.

## 4. Desktop pill states (querymt-gpui)

- [ ] 4.1 Read the gpui-kit Coding Guides and the gpui-kit-design-guides skill before the UI work. Add `delegation_stage: Option<String>` to `ToolCall` (`src/session.rs`) and project it in `src/session/projection.rs` from `ToolCallEntry::delegation_stage`. Extend the projection test next to the `child_session` assertions with `projects_the_delegation_stage`. Verify with `cargo t-gpui -E 'test(/projects_the_delegation_stage|child_session/)'`.
- [ ] 4.2 In `src/ui/session_view.rs` `delegate_pill`, render the queued, starting, linked and inert states of design D6, with the queued tooltip text from the spec. Non-linked pills swallow `on_mouse_down` and `on_click` with `cx.stop_propagation()`. Tests in the `session_view.rs` test module, using `debug_bounds` and simulated clicks on the `delegate-pill-<id>` and `tool-row-<id>` elements:
  - desktop-delegation-status / Queued delegation shows a queued pill (`queued_delegation_shows_a_queued_pill`, asserting text and tooltip);
  - / Executing delegation without a child shows starting (`executing_delegation_without_a_child_shows_starting`);
  - / Clicking a queued pill does not toggle the card (`clicking_a_queued_pill_does_not_toggle_the_card`);
  - / Clicking the header row still toggles the card (`clicking_the_header_row_still_toggles_the_card`).

  Verify with `cargo t-gpui -E 'test(/queued_pill|shows_starting|toggles_the_card|toggle_the_card/)'`.
- [ ] 4.3 Store-level tests in `src/store/open_tests.rs` with the fake agent:
  - desktop-delegation-status / Queued pill becomes a link when the child is created (`queued_pill_becomes_a_link_when_the_child_is_created`): a `tool_call_update` with stage `queued`, then `subagent_update` and the `session` reference; clicking the pill opens `c1` with Back to the parent;
  - / Pill of a session opened after the child was created (`pill_of_a_session_opened_after_the_child_was_created`): the parent's load snapshot links the tool call; the pill opens `c1`.

  Verify with `cargo t-gpui -E 'test(/becomes_a_link_when_the_child|opened_after_the_child_was_created/)'`.
- [ ] 4.4 Manual check against a local `qmtcode` with the `coder-team` profile and `max_parallel = 1`: two delegations from one session show `queued`, then `starting`, then a link without reopening. A second session's delegation starts at once. Record the result in this task.
- [ ] 4.5 `cargo fmt -p querymt-gpui -- --check`, `cargo cl-gpui`, full `cargo t-gpui`.

## 5. Integration

- [ ] 5.1 Downstream packages from `cargo tree -i querymt-agent-session-core --workspace --depth 1` and `cargo tree -i querymt-agent-protocol-types --workspace --depth 1`: `cargo t-agent`, `cargo check -p querymt-mobile-ffi --all-targets`, `cargo check -p querymt-agent-py`, `cargo t-services`. All must pass.
- [ ] 5.2 `openspec validate delegation-slots-per-session --strict` passes.

## Workflow follow-up

- Archive the change after review, once every scenario has a passing test or the recorded manual check (4.4).
