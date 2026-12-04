# Tasks

Commands:
- `cargo t-runtime`, `cargo cl-runtime`, `cargo t-agent`, `cargo t-gpui` (bin-target tests) and `cargo cl-gpui` are the `.cargo/config.toml` aliases with CI features.
- Agent tests reuse the `RestartingOwner` fixture (`detach_viewer`, `stop_owner_actor`) in `crates/agent-runtime/src/agent/handle/remote_connect.rs`.
- Desktop tests reuse the session rigs in `crates/querymt-gpui/src/store/open_tests.rs` and `src/ui/session_view.rs`.
- Before starting groups 3 and 4, read the gpui-kit Coding Guides ("State ownership", "Async work and side effects", "Events, actions, and focus", "Testing strategy") and the Design Guides ("Feedback and overlays", "Interface language", "Design review checklist").

Starts after `route-remote-session-operations` is applied.

## 1. Agent: attachment state in the load

- [x] 1.1 Replace `OpenedRemoteSession::attached: bool` with `RemoteAttachment::{Attached, Detached { reason, retry_after }}`. Fill `retry_after` from `CoolingDown`, or from the cooldown entry after the failure. `remote_attach_info` keeps the wire `attached` via `is_attached()` (design Decision 1). Verify with `cargo check -p querymt-agent-runtime --all-targets --features remote,oauth,plugin-loaders,api`, and confirm the `RemoteSessionAttachInfo` typeshare output is unchanged (`git diff` on generated types is empty).
- [x] 1.2 Add the `RemoteAttachmentMeta` serde type and insert it under `_meta.querymt.remoteAttachment` in `load_bookmarked_remote_session` (design Decision 2). Covers remote-session-sync scenarios:
  - Load of a reachable remote session reports attached → `load_of_a_reachable_remote_session_reports_attached`
  - Load with the owner unreachable reports detached → `load_with_the_owner_unreachable_reports_detached`
  - Load during a connect cooldown reports when to retry → `load_during_a_connect_cooldown_reports_when_to_retry`
  - Local session has no attachment state → `local_session_has_no_attachment_state`

  Add a serde unit test `remote_attachment_meta_omits_empty_fields`. Verify with `cargo t-runtime -E 'test(/reports_attached|reports_detached|reports_when_to_retry|has_no_attachment_state|remote_attachment_meta_/)'`.
- [x] 1.3 Covers remote-session-sync / History sync fails on a working attachment. Test `history_sync_fails_on_a_working_attachment` keeps the attachment installed and makes the owner fail the history request, then asserts `state` `attached` and `history.stale` `true`. The failure comes from the `#[cfg(test)]` task-local `FAIL_HISTORY_SYNC` in `sync_remote_for_load` (like `STALL_DIRECTORY_LOOKUP`), because a real failed request on an installed attachment turns into a replacement. Verify with `cargo t-runtime -E 'test(/history_sync_fails_on_a_working_attachment/)'`.

## 2. Agent: last-known options and attach result

- [x] 2.1 Move `SessionConfigProjection` from `acp/shared.rs` to `crates/agent-runtime/src/session/config_projection.rs` (`pub(crate)`) API unchanged, with unit tests of its own (`partial_projection_has_no_snapshot`, `complete_projection_holds_the_last_values`; design Decision 3). Verify that `cargo t-runtime -E 'test(/config/)'` passes before and after; the count grows only by the new tests (287 to 290).
- [x] 2.2 Fold the local copy's durable events through the projection in `stale_remote_snapshot` and return its `snapshot()` as the detached `config_options`. Covers remote-session-sync:
  - Detached load shows the last model → `detached_load_shows_the_last_model`
  - Detached load without recorded configuration → `detached_load_without_recorded_configuration`

  Verify with `cargo t-runtime -E 'test(/detached_load_/)'`.
- [x] 2.3 Covers remote-session-sync:
  - Attach while the owner is still unreachable → `attach_while_the_owner_is_still_unreachable`
  - Attach after the owner is back → `attach_after_the_owner_is_back`

  Both go through `_querymt/remote/attachSession` over `handle_ext_method`. `attach_after_the_owner_is_back` clears `remote_connect_cooldowns` before the attach instead of waiting out the cooldown of the detached load. Verify with `cargo t-runtime -E 'test(/attach_while_the_owner|attach_after_the_owner/)'`.
- [x] 2.4 Add a `CHANGELOG.md` "Unreleased" entry: Changed, **BREAKING** ACP behaviour — detached loads carry last-known options. Added: `_meta.querymt.remoteAttachment`. Check by reading the entry.

## 3. Desktop: parse and hold the attachment state

- [x] 3.1 Add `RemoteLink::parse` in `crates/querymt-gpui/src/session.rs` next to `SessionAccess::parse`, and `SessionView::remote_link`, set in `load_parts`. Pure tests:
  - `remote_link_parses_detached_with_retry`
  - `remote_link_parses_attached`
  - `remote_link_ignores_unknown_state`
  - `remote_link_absent_for_local_session`

  They sit in the `undo_tests` module of `session.rs`, next to the `sessionAccess` parsing test.

  Verify with `cargo t-gpui -E 'test(/remote_link_/)'`.
- [x] 3.2 Skip `apply_config` for an empty `configOptions` list in `SessionView::after_load` (design Decision 6). Covers desktop-remote-sessions / Reload of a detached session keeps the controls → `reload_of_a_detached_session_keeps_the_controls`. The core's `merge_config_options` already keeps existing ids on an empty list, so the test checks the scenario's behaviour, not the guard itself; the skip keeps the rule independent of the core's merge. Verify with `cargo t-gpui -E 'test(/reload_of_a_detached_session_keeps_the_controls/)'`.
- [x] 3.3 Add `caps.remote_attach` from `querymt/remote/attachSession` in `store.rs`, and `ReconnectState` / `ReconnectOrigin` with `OpenSession::reconnect`, `note_owner_reached` and the pure `may_retry` gate (design Decision 4). Pure tests:
  - `may_retry_waits_thirty_seconds`
  - `may_retry_waits_for_retry_after`
  - `may_retry_allows_after_both`

  Verify with `cargo t-gpui -E 'test(/may_retry_/)'`.
- [x] 3.4 Wire `note_owner_reached` into `set_option`'s success arm and the prompt success path. Covers desktop-remote-sessions:
  - Model change reconnects the session → `model_change_reconnects_the_session`
  - Failed change keeps the notice → `failed_change_keeps_the_notice`

  These are GPUI context tests in `src/store/open_tests.rs` with a scripted agent. Verify with `cargo t-gpui -E 'test(/model_change_reconnects_the_session|failed_change_keeps_the_notice/)'`.

## 4. Desktop: notice, reconnect and activation

- [x] 4.1 Render the notice above the composer in `ui/session_view.rs`: `IconName::WifiOff`, theme tokens only, a ghost `Button` "Reconnect" with accessible name "Reconnect to {node}" and a busy state (design Decision 5). Covers desktop-remote-sessions:
  - Session opened while its owner is offline → `session_opened_while_its_owner_is_offline`
  - Attached remote session shows no notice → `attached_remote_session_shows_no_notice`
  - Notice without a node label → `notice_without_a_node_label`

  These are test-window tests asserting the notice row (`debug_bounds("session-detached")`), the notice text through `detached_notice_text` (the function the renderer calls; the kit queries match accessible names, not text), the button by its accessible name, and that the composer accepts a prompt. Verify with `cargo t-gpui -E 'test(/owner_is_offline|shows_no_notice|notice_without_a_node_label/)'`.
- [x] 4.2 Manual reconnect. Covers desktop-remote-sessions:
  - Reconnect after the owner is back → `reconnect_after_the_owner_is_back`: asserts the notice is removed, the model control shows `m2` and a `session/load` was sent
  - Reconnect while the owner is still offline → `reconnect_while_the_owner_is_still_offline`: asserts "still unreachable" and that no `session/load` was sent
  - Reconnect pressed twice → `reconnect_pressed_twice`: asserts one `attachSession` request

  Verify with `cargo t-gpui -E 'test(/reconnect_after_the_owner_is_back|reconnect_while_the_owner_is_still_offline|reconnect_pressed_twice/)'`.
- [x] 4.3 Covers desktop-remote-sessions / Reconnect by keyboard → `reconnect_by_keyboard`: Tab to the button, press Enter, and assert one `attachSession` request; one more Tab focuses the composer (the button comes right before it). Verify with `cargo t-gpui -E 'test(/reconnect_by_keyboard/)'`.
- [x] 4.4 Register `observe_window_activation` in the session view and call `reconnect(Automatic)`. Use a controllable clock (inject `now` into the gate) so the tests do not sleep. Covers desktop-remote-sessions:
  - Window activated after the owner is back → `window_activated_after_the_owner_is_back`
  - Window activated again within 30 seconds → `window_activated_again_within_30_seconds`
  - Window activated during the agent's cooldown → `window_activated_during_the_agents_cooldown`
  - Automatic attempt while the owner is still offline → `automatic_attempt_while_the_owner_is_still_offline`

  Verify with `cargo t-gpui -E 'test(/window_activated_|automatic_attempt_while/)'`.
- [x] 4.5 Run the Design Guides "Design review checklist" against the notice in a real window (`cargo r-gpui`, a session bookmarked on a stopped peer):
  - keyboard path;
  - minimum window width (the notice text wraps and the button stays visible);
  - light and dark themes.

  Record the result in the PR description. This is manual verification.
- [x] 4.6 Add a `CHANGELOG.md` "Unreleased" entry under Added: QueryMT Desktop shows a detached remote session and reconnects it. Check by reading the entry.

## 5. Integration checks

- [x] 5.1 Run `cargo fmt -p querymt-agent-runtime -- --check` and `cargo fmt -p querymt-gpui -- --check`.
- [x] 5.2 Run `cargo cl-runtime` and `cargo cl-gpui`. Only warnings that already exist on the base commit are allowed.
- [x] 5.3 Full suites: `cargo t-runtime`, `cargo t-gpui` and `cargo t-agent` (all pass).
- [x] 5.4 Run `openspec validate show-detached-remote-sessions --strict`.

## Workflow follow-up

- Archive after `route-remote-session-operations` is archived, so the main specs land in order.
