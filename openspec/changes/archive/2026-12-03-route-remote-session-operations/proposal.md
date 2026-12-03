# Proposal

## Why

A remote session whose owner was unreachable when it was opened is shown from the local copy with no attachment. Several operations on such a session look only at the sessions already loaded or attached on this agent, so they fail with "unknown session" (`-32602`) instead of connecting to the owner. Changing the model and reasoning effort failed this way (fixed on this branch). Undo, redo, LLM parameter changes and the API's steer/queue still do. The routing that connects on demand only exists with the `remote` feature, so each handler is written twice (`#[cfg(feature = "remote")]` / `#[cfg(not(...))]`). That duplication is how the model change ended up on the non-connecting path.

## What Changes

- Every operation on a session that is bookmarked as remote reaches the owner. If no attachment is installed, the agent connects first (operation-recovery budget). This covers:
  - model, mode, reasoning effort and LLM parameter changes;
  - undo and redo;
  - steering and queueing through the Rust API;
  - prompts and cancellation, which already worked.
- `session/set_config_option` answers with the options from the state change's result, without reading the session's state back.
- Operations on an unknown session fail the same way with and without the `remote` feature: `-32602` with `code: "session_not_found"`. A stored local session that is not loaded but cannot be resolved stays an `-32602` "unknown session", not the current `-32603` `session_resolution_failed`.
- The slash-command catalog of a remote session is the remote catalog even when the session is not attached. Today an unattached remote session gets this node's commands.
- Session-operation routing builds with and without `remote`. The duplicated per-handler `cfg` pairs are removed. The remote-only parts move behind `cfg` in the routing module itself.
- **BREAKING (Rust API, `#[doc(hidden)] pub`):** `LocalAgentHandle::session_ref_for_agent_session` is renamed to `local_session_ref`. It is documented as never connecting a remote owner, so new callers do not choose it by mistake.
- Already applied on this branch, and specified and tested here:
  - the connecting path for model, mode and reasoning-effort changes;
  - the single option builder;
  - the `set_reasoning_effort` operation kind;
  - a DHT lookup sub-budget (a third of the connect budget), so a slow lookup leaves time for the node-manager resume;
  - a warning when a load serves the local copy because the owner was unreachable.

## Non-goals

- Telling clients that a loaded remote session is detached, and the desktop app's banner and reconnect. Both are in the follow-up change `show-detached-remote-sessions`.
- Undo-stack frames of remote sessions. The undo response still lists this node's revert states, which are empty for a remote session.
- `cfg(feature = "remote")` gates on features that do not exist without the mesh: mesh access, remote profiles, roster members, remote lifecycle and remote prompt records. They stay as they are.
- Changing connect budgets or cooldowns other than the DHT lookup share.

## Capabilities

### New Capabilities
- `remote-session-operations`: which session operations reach a remote session's owner, how a session with no attachment is connected for them, how the reply is built, and how an unknown session is reported in every build.

### Modified Capabilities
- `slash-commands`: a remote session that is not attached keeps the remote catalog ("Sessions that keep the agent-level commands").

## Impact

- **Packages:**
  - `querymt-agent-runtime`: `agent/handle/{send_agent_config,send_agent_impl,session_operation,session_config,session_control,ext_session_ops,ext_worktree_ops,core,remote_connect,model_registry}.rs` and `api/session.rs`.
  - `querymt-agent`: runtime tests that call the renamed lookup.
- **Feature flags:** `remote` (routing, connect stage budget) and builds without `remote` (shared routing now compiled; error codes aligned).
- **ACP wire:**
  - `session/set_config_option`, `session/set_model`, `session/set_mode`, `_querymt/session/undo` and `_querymt/session/redo` on an unattached remote session now succeed instead of returning `-32602`.
  - Unknown-session errors carry `code: "session_not_found"` in both builds.
  - **BREAKING** for clients matching the old non-remote error data `{"message": "unknown session"}`.
- **Public Rust API:** the rename above (**BREAKING**). `select_session_model` is `pub(crate)`.
- **No changes** to config keys, hooks, middleware, the session DB schema, typeshare types, the Extism contract or the Python bindings.
- **Docs:** a `CHANGELOG.md` "Unreleased" entry under Fixed and Changed.
