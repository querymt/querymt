# Tasks

Commands:
- `cargo t-runtime` = `cargo nextest run -p querymt-agent-runtime --features remote,oauth,plugin-loaders,api`
- `cargo cl-runtime` = the same features with clippy `--all-targets -- -D warnings`
- The build without mesh support is `cargo nextest run -p querymt-agent-runtime --features oauth,plugin-loaders,api` and `cargo clippy -p querymt-agent-runtime --all-targets --features oauth,plugin-loaders,api -- -D warnings`.

Scenario tests are named after their scenario in snake_case and live next to the `RestartingOwner` fixture in `crates/agent-runtime/src/agent/handle/remote_connect.rs`, unless a task names another place.

## 1. Already applied on this branch (verify and name after scenarios)

- [x] 1.1 Model and reasoning-effort changes go through `apply_control_change` / `execute_session_operation`. Covers:
  - remote-session-operations / Model change on a session opened while its owner was unreachable
  - remote-session-operations / Model selection through session/set_model on an unattached session
  - remote-session-operations / Reasoning effort change on an unattached session

  Landed in main with 413b5eba4. Proved by `model_change_connects_an_unattached_remote_session` and `reasoning_effort_change_connects_an_unattached_remote_session`. Both were shown to fail on the previous code with `-32602 unknown session`.
- [ ] 1.2 Rename the two tests from 1.1 after their scenarios: `model_change_on_a_session_opened_while_its_owner_was_unreachable`, `model_selection_through_session_set_model_on_an_unattached_session` (split out of the first test) and `reasoning_effort_change_on_an_unattached_session`. Verify with `cargo t-runtime -E 'test(/unattached_session|owner_was_unreachable/)'`.
- [ ] 1.3 Configuration change answers with the owner's state. Covers remote-session-operations / Mode change answer reflects the owner. Rename `mode_change_after_the_owner_restarted`'s config assertion into `mode_change_answer_reflects_the_owner`, or keep the existing `remote_ext.rs` assertion and add the named test. Verify with `cargo t-agent -E 'test(/mode_change_answer_reflects_the_owner/)'`.

## 2. Rename the registry-only lookup

- [ ] 2.1 Rename `LocalAgentHandle::session_ref_for_agent_session` to `local_session_ref` in `querymt-agent-runtime` and `querymt-agent` (22 references). Add the `# Errors` doc section and the "never connects a remote owner; use `execute_session_operation`" note (design Decision 7). Verify:
  - `rg session_ref_for_agent_session crates` returns nothing;
  - `cargo check -p querymt-agent-runtime --all-targets --features remote,oauth,plugin-loaders,api`;
  - `cargo t-agent --no-run`.

## 3. Build the routing in every configuration (remove the cfg pairs)

- [ ] 3.1 Remove `#[cfg(feature = "remote")]` from `mod session_operation` in `handle/mod.rs`. Gate the remote parts inside the module (design Decision 1):
  - the `Remote` location arm;
  - the recovery in `with_remote_attachment`;
  - `ResolvedSession::connected`;
  - `SessionOperationError::{Connect, OutcomeUnknown}`.

  Add `SessionOperationError::RemoteUnsupported`. Keep every match exhaustive (no `_` arm). Verify with `cargo check -p querymt-agent-runtime --all-targets` both with `--features remote,oauth,plugin-loaders,api` and with `--features oauth,plugin-loaders,api`.
- [ ] 3.2 Add `SessionOperationError::Local(agent_client_protocol::Error)` for the `SessionLocation::Local` lookup error, and return it unchanged from `into_acp_error` (design Decision 2). Covers remote-session-operations / Mode change for a stored session that is not loaded. Test `mode_change_for_a_stored_session_that_is_not_loaded` asserts `-32602` and the message "unknown session". Verify with `cargo t-runtime -E 'test(/stored_session_that_is_not_loaded/)'` and the same filter in the build without mesh support.
- [ ] 3.3 Delete the `#[cfg(not(feature = "remote"))]` halves and the `#[cfg(feature = "remote")]` markers on these handlers:
  - `prompt` and `cancel` in `send_agent_impl.rs`;
  - `submit_input` and `discard_queued_input` in `ext_session_ops.rs`;
  - `apply_control_change` and the `model` meta parsing in `send_agent_config.rs`.

  `cancel` accepts `NotFound` and `Local` errors with code `-32602`. Covers:
  - remote-session-operations / Cancel for an unknown session is accepted
  - remote-session-operations / Cancel for a stored session that is not loaded

  Tests are `cancel_for_an_unknown_session_is_accepted` and `cancel_for_a_stored_session_that_is_not_loaded`. Verify:
  - `rg -n 'cfg\(not\(feature = "remote"\)\)' crates/agent-runtime/src/agent/handle/{send_agent_impl,ext_session_ops,send_agent_config}.rs` returns nothing;
  - both feature sets pass `-E 'test(/^.*cancel_for_/)'`.
- [ ] 3.4 Covers remote-session-operations / Configuration change for an unknown session and / Prompt for an unknown session without mesh support:
  - rename `config_change_of_an_unknown_session_is_invalid_params` to `configuration_change_for_an_unknown_session`;
  - add `prompt_for_an_unknown_session_without_mesh_support` under `#[cfg(not(feature = "remote"))]` in `crates/agent-runtime/src/agent/handle/session_operation.rs` tests.

  Both assert code `-32602` and data `code` `session_not_found`. Verify each test in the feature set that compiles it.
- [ ] 3.5 Run the whole runtime suite in both configurations to confirm the handler behaviour did not change elsewhere: `cargo t-runtime`, then the build without mesh support. Both must report 0 failed.

## 4. Typed parsing of configuration requests

- [ ] 4.1 Replace the string match in `handle_set_session_config_option` with `impl TryFrom<&SetSessionConfigOptionRequest> for ConfigOptionChange` (design Decision 6). Add unit tests in `send_agent_config.rs`:
  - `config_option_request_parses_model_with_node`
  - `config_option_request_rejects_unknown_config_id`
  - `config_option_request_rejects_invalid_effort`
  - `config_option_request_maps_auto_effort_to_none`

  Verify with `cargo t-runtime -E 'test(/config_option_request_/)'`.

## 5. Route the remaining operations

- [ ] 5.1 Add `SessionOperation::{SetLlmConfig, Undo, Redo}`, listed explicitly in `as_str` and `safety` as `NonIdempotent`. Extend the existing safety unit test in `session_operation.rs` to assert the three new kinds. Verify with `cargo t-runtime -E 'test(/session_operation/)'`.
- [ ] 5.2 Route `set_llm_config` through `execute_session_operation`. A remote session's `provider_node_id` defaults to this node. Covers remote-session-operations / LLM parameters on an unattached session. Test `llm_parameters_on_an_unattached_session` checks the owner actor's `GetLlmConfig`. Verify with `cargo t-runtime -E 'test(/llm_parameters_on_an_unattached_session/)'`.
- [ ] 5.3 Add `UndoError::into_routed` next to `impl RemoteCallError for UndoError`, and route `undo`/`redo` with the nested `Result` (design Decision 4). Covers:
  - remote-session-operations / Undo on an unattached session
  - remote-session-operations / Redo on an unattached session

  Tests `undo_on_an_unattached_session` and `redo_on_an_unattached_session` send `_querymt/session/undo` / `_querymt/session/redo` and assert that the response `message` is the owner's refusal (e.g. "No snapshot backend configured" / "Nothing to redo"), not "Session not found". Unit test `undo_error_into_routed_keeps_domain_errors` covers `Transport`, `AccessDenied` and `NothingToRedo`. Verify with `cargo t-runtime -E 'test(/on_an_unattached_session|into_routed/)'`.
- [ ] 5.4 Route `Session::steer` and `Session::queue` in `api/session.rs` through `execute_session_operation` with `SubmitInput { has_key: false }`. Covers remote-session-operations / Steering through the agent API on an unattached session. Test `steering_through_the_agent_api_on_an_unattached_session` asserts the owner actor received the queued input. Verify with `cargo t-runtime -E 'test(/steering_through_the_agent_api/)'`.
- [ ] 5.5 Covers remote-session-operations / Owner still offline when the model is changed. Test `owner_still_offline_when_the_model_is_changed`:
  - uses `RestartingOwner`, `detach_viewer`, then `stop_owner_actor`;
  - asserts a remote-connect error marked retryable;
  - asserts the local copy's model is unchanged.

  Verify with `cargo t-runtime -E 'test(/owner_still_offline_when_the_model_is_changed/)'`.

## 6. Location checks use the bookmark

- [ ] 6.1 `slash_command_catalog` decides "remote" from `remote_owner_bookmark` (design Decision 3). Covers slash-commands / Remote session opened while its owner was unreachable. Test `remote_session_opened_while_its_owner_was_unreachable`:
  - the viewer's folder holds `.qmt/commands/explain.md`;
  - the session is detached;
  - assert `explain` is absent and the built-ins equal those for the attached session.

  Verify with `cargo t-runtime -E 'test(/remote_session_opened_while_its_owner_was_unreachable/)'`.
- [ ] 6.2 `WorktreeHost::is_local` and the session cwd resolution use the bookmark check, and the reply-stream retirement uses `owned_session_ref`. The existing worktree tests must keep passing: `cargo t-runtime -E 'test(/worktree/)'`.
- [ ] 6.3 Document at `set_session_bridge` and `confirm_session_profile` why `local_session_ref` is correct there (local-only by construction). Check by reading the diff.

## 7. Connect budget and logging (applied code, rule fixes)

- [ ] 7.1 Replace the `log::info!` in the DHT sub-budget fallback with structured `tracing::info!` (`session_id`, `lookup_budget_ms`) (design Decision 8). Verify with `cargo cl-runtime`.
- [ ] 7.2 Covers remote-session-operations / Slow directory lookup on open. Test `slow_directory_lookup_on_open` holds a never-completing directory lookup with a test hook in `lookup_remote_session_actor`, or by publishing nothing under the scoped name while a node manager serves the session. It asserts that the load is attached (an attachment is installed) within the open budget. Verify with `cargo t-runtime -E 'test(/slow_directory_lookup_on_open/)'`.
- [ ] 7.3 Covers remote-session-operations / Owner unreachable on open. Test `owner_unreachable_on_open`:
  - uses a `tracing` test subscriber;
  - loads a detached bookmarked session with the owner stopped;
  - asserts the load succeeds and one WARN event carries `session_id` and `node_id`.

  Verify with `cargo t-runtime -E 'test(/owner_unreachable_on_open/)'`.

## 8. Docs and changelog

- [ ] 8.1 Add `CHANGELOG.md` "Unreleased" entries:
  - Fixed: operations on a remote session opened while its owner was unreachable now connect the owner.
  - Fixed: the slash catalog of an unattached remote session.
  - Changed, **BREAKING** Rust API: `session_ref_for_agent_session` → `local_session_ref`.
  - Changed, **BREAKING**: unknown-session error data without mesh support.

  Check by reading the entry.

## 9. Integration checks

- [ ] 9.1 Run `cargo fmt -p querymt-agent-runtime -- --check` and `cargo fmt -p querymt-agent -- --check`.
- [ ] 9.2 Run `cargo cl-runtime` and `cargo clippy -p querymt-agent-runtime --all-targets --features oauth,plugin-loaders,api -- -D warnings`. Only warnings that already exist on the base commit are allowed (compare with `git stash`).
- [ ] 9.3 Downstream: `cargo t-agent` (all pass), `cargo check -p querymt-agent-py -p querymt-mobile-ffi` and `cargo t-gpui --no-run`.
- [ ] 9.4 Run `openspec validate route-remote-session-operations --strict`.

## Workflow follow-up

- Implement `show-detached-remote-sessions` after this change; it depends on the routing here.
- Archive the change after review.
