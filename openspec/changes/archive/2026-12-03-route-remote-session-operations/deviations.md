# Deviations

## DEV-1: `mode_change_answer_reflects_the_owner` lives in the runtime crate
- Ref: tasks.md 1.3
- Planned: rename/keep the `remote_ext.rs` assertion in `crates/agent`, verified with `cargo t-agent -E 'test(/mode_change_answer_reflects_the_owner/)'`.
- Implemented: the named test is in `crates/agent-runtime/src/agent/handle/remote_connect.rs` (next to `RestartingOwner`), setting the owner's effort to `high`, then the mode to `review` through `session/set_config_option`, and asserting the `mode`, `reasoning_effort` and `model` options. The existing assertion in `crates/agent/src/runtime_tests/handle/remote_ext.rs` (inside a large multi-step test) is kept unchanged. Verified with `cargo t-runtime -E 'test(/mode_change_answer_reflects_the_owner/)'`, not `cargo t-agent`.
- Why: the `remote_ext.rs` assertion is one step of a much longer test; extracting it needs that test's full owner/viewer fixture. The runtime fixture makes the scenario a one-purpose test.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: the task allowed adding the named test; the runtime crate is the default home of scenario tests (tasks.md header). tasks.md 1.3 now names the runtime crate and `cargo t-runtime`.

## DEV-2: engine functions stay `cfg(feature = "remote")`; `execute_session_operation` splits internally
- Ref: tasks.md 3.1, design.md Decision 1
- Planned: `with_remote_attachment` is built in every configuration, with only its recovery branch gated.
- Implemented: `with_remote_attachment` and `with_remote_attachment_until` (which take a `ConnectedRemoteSession` and a deadline for recovery) are gated as a whole. `execute_session_operation` is built in every configuration and has a `cfg(remote)` body (`with_remote_attachment`) and a `cfg(not(remote))` body (resolve with `session_ref_for_operation`, invoke once, map to `Failed`). `ReplayRule`, `can_retry*`, `after_retry`, `ResolvedSession::{connected, from_connected}` and `SessionOperationError::{Connect, OutcomeUnknown}` are gated. All cfgs are inside `session_operation.rs`.
- Why: every caller of `with_remote_attachment*` is itself remote-only (loads, resume, history) and passes remote types as parameters; gating a branch inside would need `cfg` on parameters.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: the decision's point holds (the module is built in every configuration, every cfg stays inside `session_operation.rs`, the handlers have no cfg pairs, local behaviour is identical). Which items are gated is a detail; design.md Decision 1 and tasks.md 3.1 now list what is gated.

## DEV-3: `SessionOperationError::Unavailable` renamed to `Local`; stored-unloaded test moved
- Ref: tasks.md 3.2
- Planned: add `SessionOperationError::Local(agent_client_protocol::Error)`.
- Implemented: the base already had an identical variant named `Unavailable(Error)`; it is renamed to `Local`. The existing test `control_change_of_a_stored_but_unloaded_session_is_unknown` (remote-only module) is replaced by `mode_change_for_a_stored_session_that_is_not_loaded` in `session_operation.rs` tests, which compile in both builds. `configuration_change_for_an_unknown_session` (renamed) stays in `remote_connect.rs` (needs `RestartingOwner`) and now also asserts `code: session_not_found`.
- Why: the spec requires the test to run without mesh support too.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: same variant, same behaviour as Decision 2 asks; a rename instead of a duplicate. tasks.md 3.2 updated.

## DEV-4: dead-code allowances without `remote`
- Ref: design.md Decision 1
- Planned: no mention.
- Implemented: `#[cfg_attr(not(feature = "remote"), allow(dead_code))]` on `SessionOperationSafety`, `SessionOperation::{safety, Read}` and `ResolvedSession::attachment_id`, which only the remote recovery/load paths use.
- Why: avoid new warnings in the build without `remote` now that the module is compiled there.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: scoped to the no-remote build and to items only the remote paths read; noted in design.md Decision 1.

## DEV-5: `UndoError::into_routed` lives in `undo.rs`
- Ref: tasks.md 5.3, design.md Decision 4
- Planned: `into_routed` next to `impl RemoteCallError for UndoError` in `agent/remote/remote_call.rs`.
- Implemented: it is an `impl UndoError` method in `crates/agent-runtime/src/agent/undo.rs`, next to `from_transport_failure`. The unit test `undo_error_into_routed_keeps_domain_errors` is in `undo.rs` (`routed_tests`).
- Why: `remote_call` is compiled only with `remote`, but `undo`/`redo` are routed through `execute_session_operation` in every build and need the split.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: the split is the one method Decision 4 asks for; only its file differs, forced by the feature gate. design.md Decision 4 and tasks.md 5.3 updated.

## DEV-6: undo/redo of an unknown session stay a `success: false` ext response; steering test shape
- Ref: remote-session-operations / "Unknown session reported the same in every build", tasks.md 5.3, 5.4
- Planned: undo/redo on an unknown session fails with `-32602` `session_not_found`; the steering test asserts the owner received the queued input while a run is in progress.
- Implemented:
  - `LocalAgentHandle::undo`/`redo` return `UndoError`, which has no ACP code, and the ext handlers report any `UndoError` as `success: false` with the message. `SessionOperationError::into_undo_error` therefore maps `NotFound`/`Local` to `UndoError::Other("Session not found: <id>")`, the message these calls returned before. The `-32602` shape is not produced for undo/redo.
  - `steering_through_the_agent_api_on_an_unattached_session` shows the owner receives the input by (1) `steer` on the idle owner failing with the owner's turn-control error rather than "unknown session", and (2) `queue` on the unattached session producing a `PromptReceived` event in the owner's event stream. It does not hold a run in progress.
  - The ext method names are `querymt/session/undo` and `querymt/session/redo` (no leading underscore), as registered in `ext.rs`.
- Why: changing the undo ext response contract is out of scope (no wire change was proposed); a run in progress needs a provider that blocks, which the fixture does not have.
- Contradicts a requirement or design decision: yes (undo/redo for an unknown session does not report `-32602` `session_not_found`)
- Status: resolved
- Ruling:
  - Undo/redo (the part that contradicted the spec): fixed in review. The spec requirement "Unknown session reported the same in every build" names undo and redo, and the proposal lists the ext methods under the ACP wire changes. `LocalAgentHandle::{undo_routed, redo_routed}` (`session_config.rs`) keep the routing failure apart from the owner's answer, and `undo`/`redo` keep their public signature and old messages. The ext handlers (`ext_session_ops.rs`) return `into_acp_error()` when `SessionOperationError::is_unknown_session()` (`NotFound`, or a `Local` `-32602` lookup error), so the answer is `-32602` `session_not_found` (or "unknown session" for a stored, unloaded session). The owner's refusals stay `success: false`. `cancel` now uses the same predicate. The `crates/agent` tests that pinned the old payload are now `querymt_session_{undo,redo}_unknown_session_is_session_not_found`. The desktop client already handles an error reply (`session/open.rs` `finish_undo_op`). The CHANGELOG BREAKING entry names the change.
  - Steering test shape: accepted. The requirement (the owner receives steer/queue input) is shown: `steer` is answered by the owner's turn control, and `queue` shows up as `PromptReceived` on the owner. Routing does not depend on whether a run is in progress. tasks.md 5.4 describes the test as written.
  - Ext method names: accepted. The spec's `_querymt/...` is the wire name (the ACP ext prefix), and `querymt/...` is the name the handler registers after the prefix is stripped. Both name the same method.

## DEV-7: slash-catalog test puts `explain` in the viewer's agent-level registry
- Ref: tasks.md 6.1
- Planned: the viewer's folder holds `.qmt/commands/explain.md`.
- Implemented: `remote_session_opened_while_its_owner_was_unreachable` (runtime crate, `RestartingOwner`) stores a registry holding `explain` in the viewer's `config.slash_command_registry`, which is what the agent loads from its own folder at startup. The test fails when `is_remote_session` is forced to `false` (the old behaviour) and passes with the bookmark check.
- Why: the runtime fixture has no workspace/discovery setup; the agent-level registry is the registry an unattached session fell back to.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: the registry used is the one the old code leaked into an unattached session's catalog, so the test catches the regression (verified by the coder against `is_remote_session == false`). tasks.md 6.1 updated.

## DEV-8: `is_remote_session` accepts an attached remote actor as well as a bookmark; resolver falls back to a live local actor
- Ref: tasks.md 6.1, 6.2, design.md Decision 3; session_operation.rs `session_ref_for_operation`
- Planned: "is remote" comes from `remote_owner_bookmark(..).is_some()` only; `SessionLocation::NotFound` is `session_not_found`.
- Implemented:
  - `is_remote_session` is true when the registry holds an attached remote actor (the old test) or the session is bookmarked as remote. An existing `crates/agent` test (`remote_session_catalog_lists_only_compact`) attaches a remote actor without a bookmark and must keep the remote catalog.
  - `session_ref_for_operation` resolves `SessionLocation::NotFound` through `local_session_ref` first, so a live local actor registered without a stored row (the profile-bound undo/redo tests in `crates/agent`) keeps working; only when no actor exists is the error `NotFound` (`session_not_found`).
- Why: both are regressions found by `cargo t-agent` against the stricter plan; each only widens what counts as local/remote to match behaviour that existed before.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: a session with a live actor on this agent is not one "the agent does not know", so the unknown-session requirement still holds (`configuration_change_for_an_unknown_session` and the undo/redo unknown-session tests pass). An attached remote actor is remote by any reading of Decision 3. Before this change the fallback case had no recovery either: it failed as `NotFound`. design.md Decision 3 updated.
