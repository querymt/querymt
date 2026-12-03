# Design

## Context

See proposal.md (Why). Code this builds on:

- **Agent, load path.**
  - `crates/agent-runtime/src/agent/handle/model_registry.rs` `open_remote_session` returns `OpenedRemoteSession { snapshot, profile, config_options, attached: bool }`.
  - On `RemoteLoadError::Connect` with `owner_unreachable()` it serves `stale_remote_snapshot`, with `attached: false` and `config_options: Vec::new()`. It now logs a warning (`route-remote-session-operations`).
  - `build_remote_attach_snapshot` sets `history.stale = Some(true)` whenever the history sync failed, including on an installed attachment. That is why `stale` alone cannot mean "detached".
- **Agent, response building.**
  - `crates/agent-runtime/src/agent/handle/core.rs` `load_bookmarked_remote_session` builds the `session/load` `_meta` (`location`, `nodeId`, `nodeLabel`, `cwd`, `title`, profile). It drops `opened.attached`.
  - `crates/agent-runtime/src/control/remote.rs` `remote_attach_info` already copies `attached` and `config_options` into `RemoteSessionAttachInfo`, the `_querymt/remote/attachSession` response (typeshare).
- **Agent, connect.**
  - `remote_connect.rs` `connect_remote_session_gated` turns an `ExtensionAttach` of a bookmarked session into `ExplicitReconnect` with `ReplaceCurrent`.
  - `check_connect_cooldown` holds `CoolingDown { retry_after_ms }`. The explicit reconnect cooldown is capped at `EXPLICIT_RECONNECT_COOLDOWN_MAX_MS`.
- **Agent, reusable config projection.** `crates/agent-runtime/src/acp/shared.rs` `SessionConfigProjection` already folds `SessionConfigChanged`, `SessionModeChanged` and `ProviderChanged` events into config options. Its `snapshot()` returns `None` unless `mode`, `reasoning_effort` and `model` are all present. The struct is private to `shared.rs`.
- **Desktop, load.**
  - `crates/querymt-gpui/src/session/view.rs` `SessionView::load_parts` reads `SessionAccess::parse` (`_meta.querymt.sessionAccess`) and `configOptions`.
  - `apply_config` merges options into the core header (`agent-session-core` `merge_config_options`, which keeps existing ids) and then `select_from`.
  - `crates/agent-session-core/src/view.rs` `HistoryPaging.stale` is decoded but dropped by `crates/querymt-gpui/src/session/projection.rs`.
- **Desktop, session entity and rendering.**
  - `crates/querymt-gpui/src/session/open.rs` `OpenSession` owns `link.rpc`, `load` (sets `view.loading = true`), `reload` (new `SessionView`), `set_option` and `load_seq` stale-result rejection.
  - `crates/querymt-gpui/src/ui/session_view.rs` renders the read-only notice in place of the composer (`SessionAccess::describe`, `IconName::Lock`) and gates prompts with `Blocked::*`.
  - Window activation is observed in `crates/querymt-gpui/src/quick/panel.rs` with `cx.observe_window_activation`.
- **Desktop, capabilities.** `crates/querymt-gpui/src/store.rs` builds `OpenSession` caps from `querymt/capabilities` methods (`has("querymt/session/discardQueuedInput")`). `crates/agent-runtime/src/control/capabilities.rs` advertises `querymt/remote/attachSession`.

## Goals / Non-Goals

**Goals:**
- One additive wire field that separates "detached" from "stale history".
- Last-known options built from the existing projection, with no new event kinds.
- The desktop app holds one explicit reconnect state per open session, with no duplicate requests and no stale results applied.
- The changed Rust follows rust-skills. The desktop UI follows the gpui-kit Coding and Design Guides.

**Non-Goals:**
- A server push when attachment state changes.
- Sidebar or quick-panel indicators.
- Changing `attachSession` or its cooldown.

## Decisions

### 1. Replace `OpenedRemoteSession::attached: bool` with an enum
- Add `RemoteAttachment::{Attached, Detached { reason: DetachReason, retry_after: Option<Duration> }}`, where `DetachReason::OwnerUnreachable` is the only variant for now (`type-enum-states`).
- `retry_after` comes from the connect error when it is `CoolingDown`. Otherwise it comes from reading the session's cooldown entry right after the failure, because the failed connect has just recorded one. The read uses the same `remote_connect_cooldowns` lock and is never held across `.await` (`async-no-lock-await`).
- `remote_attach_info` keeps the wire `attached: bool` via `RemoteAttachment::is_attached()` (`name-is-has-bool`), so `RemoteSessionAttachInfo` and its typeshare type stay unchanged.

Alternative considered: adding fields next to the bool. Rejected because it allows impossible states, such as `retry_after` while attached.

### 2. Wire shape of `_meta.querymt.remoteAttachment`
- A `#[derive(Serialize)]` type `RemoteAttachmentMeta` with:
  - `#[serde(rename_all = "camelCase")]` (`serde-rename-all`);
  - `state` as an enum with `#[serde(rename_all = "snake_case")]` (`serde-enum-representation`, externally a plain string);
  - `#[serde(skip_serializing_if = "Option::is_none")]` on `reason`, `node_label` and `retry_after_ms` (`serde-skip-empty`).
- `retry_after_ms` is a `u64` built with `Duration::as_millis` and `u64::try_from(..).unwrap_or(u64::MAX)` (`num-cast-try-from`), instead of the `as u64` used in `check_connect_cooldown`.
- It is inserted by `load_bookmarked_remote_session` under `meta["querymt"]["remoteAttachment"]`, next to the existing `sessionAccess` convention. Local loads add nothing.

Alternative considered: a top-level `_meta.attached`. Rejected because the GUI already reads `_meta.querymt.*` for access state.

### 3. Last-known options from the shared projection
- Move `SessionConfigProjection` out of `acp/shared.rs` into `crates/agent-runtime/src/session/config_projection.rs` as `pub(crate)` (`proj-pub-crate-internal`).
- Keep `observe(&AgentEventKind)` and `snapshot()` unchanged, so live ACP translation keeps the exact behaviour. It had no tests of its own (the translator tests that exercise it stay in `acp/shared.rs`); the new module gets unit tests of the "no partial snapshot" rule.
- `stale_remote_snapshot` folds the durable events it already reads for the session through the projection, and returns `snapshot().unwrap_or_default()` as `config_options`.
- The "no partial snapshot" rule is the reason for the spec scenario "Detached load without recorded configuration".
- The fold is a single pass over an iterator (`perf-iter-lazy`) with no intermediate collection.

### 4. Desktop: state lives on `OpenSession`; `SessionView` stores what the load said
- **`SessionView`** gets `remote_link: Option<RemoteLink>`. `RemoteLink { node_id, node_label, detached: Option<Detached> }` and `Detached { retry_after: Option<Duration>, loaded_at: Instant, still_unreachable: bool }` are parsed in `crates/querymt-gpui/src/session.rs`, next to `SessionAccess::parse`, by `RemoteLink::parse(&Value) -> Option<Self>` (`api-parse-dont-validate`). An unknown `state` value parses as `None`, so the notice is never guessed.
- **`OpenSession`** owns the reconnect as an explicit state, per gpui-kit "State ownership" and "Async work and side effects" (domain state in the feature entity; explicit idle/loading/failed states; duplicate submissions prevented):

```mermaid
stateDiagram-v2
  [*] --> Idle
  Idle --> Running: Reconnect pressed / window activated (gate open)
  Running --> Idle: attached:false or error (manual: still_unreachable = true)
  Running --> Attached: attached:true and load_seq unchanged
  Attached --> [*]: notice removed, options applied, load()
  Idle --> Attached: prompt or option change succeeded
```

- `ReconnectState::{Idle, Running { origin: ReconnectOrigin }}` with `ReconnectOrigin::{Manual, Automatic}`. `Manual` shows the busy state. `Automatic` shows nothing and changes nothing on failure.
- **Result handling.** The result is applied only if `load_seq` is unchanged and the view still has `remote_link.detached`. This is the gpui-kit rule "attach a revision and reject stale work".
- **On attach.**
  - The returned `config_options` go through `apply_config`, then `load(cx)`, never `reload`, so the transcript stays while the load runs (gpui-kit: preserve usable previous data during refresh).
  - The new load's `remoteAttachment.state` `attached` clears `detached`.
- **Automatic gate.** A pure function `fn may_retry(now, last_attempt, detached) -> bool` implements the 30 s minimum and `retry_after` (`test-*`: pure state-transition tests first). The interval is `const AUTO_RECONNECT_INTERVAL: Duration = Duration::from_secs(30)` (`const-vs-static`), compared with `saturating_duration_since` (`num-overflow-explicit`).
- **Clearing.** `set_option`'s success arm and the prompt success path call `OpenSession::note_owner_reached`, which clears `detached`. Failure arms leave it, so a remote-connect error keeps the notice.
- **Capability.** `caps.remote_attach = has("querymt/remote/attachSession")`, built in `store.rs` like `discard_queued`. Without it there is no `Reconnect` button and no automatic attempt (gpui-kit: hide an inapplicable action).

### 5. Desktop: rendering and activation
- **Where the notice renders.** `ui/session_view.rs` renders the notice above the composer, not in place of it, because the session stays writable.
- **Visual treatment.** It is an inline `h_flex` in the read-only notice's visual language: `p.surface`, `p.border`, muted text, and `IconName::WifiOff` (already used by `ui/mesh_sharing.rs` for "Offline").
- **The button.** A `Button` (`ghost`), not a `Link`, because it is an in-app command. Its accessible name is "Reconnect to {node}". The busy state uses the kit button's loading state.
- **Why an inline notice.** Design Guides, "Feedback and overlays": no overlay, the smallest surface that fits. The notice is exceptional, actionable state in the current task.
- **Copy** (Design Guides, "Interface language": name the object and the state; no "Error:" prefix):
  - "{node} is unreachable — showing the last saved copy."
  - "{node} is still unreachable." after a failed manual attempt.
- **Activation.** The `SessionView` UI entity registers `cx.observe_window_activation` once, at construction, and keeps the `Subscription` (gpui-kit "Events, actions, and focus"). On activation it calls `open.update(|o, cx| o.reconnect(ReconnectOrigin::Automatic, cx))`. The gate in Decision 4 decides whether to send.
- **Keyboard.** The button sits in the session view's tab order after the transcript and before the composer, and Enter activates it (spec "Reconnect by keyboard").

### 6. Empty `configOptions` keeps the controls
- `SessionView::after_load` skips `apply_config` when the list is empty.
- Because `load()` keeps the `SessionView`, the existing header options survive a reload of a detached session.
- `reload()` (a fresh view) is not used by any of the new paths.

## Risks / Trade-offs

- **[Behaviour change for other ACP clients].** Detached loads now carry options. → Marked **BREAKING** in the proposal. The new field is the supported signal.
- **[Automatic attempts on a flaky owner].** → At most once per 30 s per session, never before `retryAfterMs`. On the agent side an attach of a bookmarked session is an explicit reconnect, whose cooldown is capped, so the app-side 30 s interval is what limits the rate.
- **[Stale result after the user navigated].** → `load_seq` and `detached` are checked before applying, and the work holds a `WeakEntity`.
- **[Projection move].** → `SessionConfigProjection` keeps its API; the translator tests that exercise it keep passing. Run `cargo t-runtime -E 'test(/config/)'` before and after: every test passes, and the count grows only by the new tests.

## Migration Plan

- Additive wire field, no persisted state.
- Older desktop builds ignore the field, and newer builds treat its absence as "attached or local".
- Rollback is reverting the change.
