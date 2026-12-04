# Proposal

## Why

When a remote session's owner does not answer on open, the agent serves the session from its local copy with no attachment. The `session/load` response then carries no configuration options and only `history.stale: true`. QueryMT Desktop ignores both:
- the transcript looks live;
- the model, mode and reasoning-effort controls are blank;
- nothing tells the user the owner was unreachable or offers to reconnect.

`history.stale` cannot even tell a detached session apart from an attached one whose history sync failed.

## What Changes

- A `session/load` of a bookmarked remote session reports its attachment in `_meta.querymt.remoteAttachment` (additive ACP field):
  - `state`: `attached` or `detached`;
  - `reason`: `owner_unreachable` when detached;
  - `nodeId` and `nodeLabel`;
  - `retryAfterMs` when the agent is cooling down after failed connects.
- A detached load answers with the session's last-known configuration options (mode, reasoning effort, model), rebuilt from the local copy's events, instead of an empty list. If the local copy does not hold all three, the list stays empty.
- QueryMT Desktop:
  - shows a detached remote session with a notice above the composer that names the unreachable node, and a `Reconnect` button. The composer, prompts and option changes stay available, because the agent connects on demand (`route-remote-session-operations`);
  - `Reconnect` sends `_querymt/remote/attachSession`. On `attached: true` it clears the notice, applies the returned options and reloads the transcript. On `attached: false` the notice stays and says the node is still unreachable;
  - retries automatically and quietly when the window becomes active, at most once per 30 s and not before `retryAfterMs`. The same attach, applied only on success, with no loading state while it runs;
  - clears the notice when a prompt or option change on the session succeeds, because that change connected the owner;
  - keeps model, mode and effort controls filled for a detached session: a load with an empty `configOptions` list no longer blanks them.

## Non-goals

- New ACP notifications for attachment state changes after load. The app infers "attached" from a successful reconnect, prompt or option change.
- Showing the detached state in the session sidebar or the quick panel.
- Clients other than QueryMT Desktop. The field is additive, and other clients ignore it.
- Changing the connect budgets, cooldowns or `attachSession` semantics. An attach of a bookmarked session is already a repair reconnect.

## Capabilities

### New Capabilities
- `desktop-remote-sessions`: how QueryMT Desktop shows a remote session's connection to its owner, and how it reconnects one that is detached.

### Modified Capabilities
- `remote-session-sync`: a load of a remote session reports whether it is attached, and a detached load carries the last-known configuration options.

## Impact

- **Packages:**
  - `querymt-agent-runtime`: `agent/handle/{core,model_registry}.rs` and the config projection in `acp/shared.rs`, which moves to a shared module.
  - `querymt-gpui`: `src/session.rs`, `src/session/{view,open,projection}.rs`, `src/ui/session_view.rs`, `src/store.rs`.
  - `querymt-agent`: downstream tests.
- **Feature flags:** `remote` (load metadata and last-known options). `querymt-gpui` has no features.
- **ACP wire:**
  - new optional `_meta.querymt.remoteAttachment` on `session/load` responses of remote sessions (additive, not breaking);
  - non-empty `configOptions` on detached loads (previously `[]`). A client that treated `[]` as "detached" must read the new field instead, so this is marked **BREAKING** per project rules for ACP behaviour changes.
- **Unchanged:**
  - typeshare types: `RemoteSessionAttachInfo` is used as is, since it already carries `attached` and `config_options`;
  - config keys, hooks, middleware, session DB schema, Extism contract, Python bindings.
- **Docs:** `CHANGELOG.md` "Unreleased" (Added: desktop reconnect; Changed: detached load options). `crates/querymt-gpui/knowledge` does not need an update.
- **Depends on:** `route-remote-session-operations`, for prompts and option changes on a detached session to connect the owner.
