# Design

## Context

See proposal.md (Why) for the incident. The relevant code as it stands:

- **Slots.** `crates/agent-runtime/src/delegation/core.rs` `DelegationOrchestrator` holds one `max_parallel: Arc<tokio::sync::Semaphore>` sized from `DelegationSettings::max_parallel` (`crates/agent-runtime/src/config/delegates.rs`; `[quorum] max_parallel_delegations` maps onto it in `crates/agent/src/api/agent.rs`). There is one orchestrator per root agent (`crates/agent-runtime/src/delegation/root.rs`, `DelegationOrchestrator::new`), and `qmtcode` caches one runtime per profile id (`crates/agent/src/profiles.rs`), so every session of a profile shares the semaphore. The spawned delegation task in `DelegationOrchestrator::handle_envelope` waits for `start_rx`, then for `max_parallel.acquire_owned()` inside the `delegation.queue_wait` span, then emits stage `Executing` and calls `execute_delegation`, which forks the child (`SessionForked`).
- **Stage events.** `WorkflowActivity::new` already emits `DelegationStageChanged { stage: Queued }` (ephemeral, on the parent stream) when the task is spawned, and `Executing` after the permit is acquired. `querymt-agent-services` `control/delegation_notifications.rs` `DelegationUpdateProjector` folds these into a `DelegationUpdateNotification` snapshot that already carries `tool_call_id`, `stage` and `child_session_id`.
- **ACP translation.** `crates/agent-runtime/src/acp/shared.rs` `AcpLiveEventTranslator::subagent_updates` returns nothing while `child_session_id` is `None`. Once a child exists it sends `subagent_update`, then the `session` reference (`session_reference_update`) guarded by `announced_children.insert(child)`, which marks the child announced even when `tool_call_id` is still `None`, so the reference is then never sent.
- **Load.** `crates/agent-runtime/src/session/load_snapshot.rs` merges journal and live delegation state (`merge_live_delegations`) and turns the ones with a child into `subagentUpdates` (`subagent_updates`). The child links also ride in the summary's `child_sessions` (`querymt-agent-services` `session/history_window.rs`).
- **Session core.** `crates/agent-session-core`: `ToolCallEntry.child_session_id` is set by `link_child_session` (`client.rs`) from `session` content and from the summary (`snapshot.rs` `hydrate_summary`). `link_child_session` ignores unknown tool call ids, and `history.rs` `history_page` prepends older pages without re-applying links.
- **Desktop.** `crates/querymt-gpui/src/ui/session_view.rs` `delegate_pill` renders an inert pill when `child_session` is `None`; the click then reaches the header row's `toggle_expanded`.
- **In-flight change.** `adopt-acp-subagents-cursors-usage` (task 4.6, open) will delete `querymt/session/delegationUpdate` and `delegationUpdates`. This design must not make clients depend on either.

## Goals / Non-Goals

**Goals:**
- Slots keyed by parent session, with the same queueing order, watchdog accounting and shutdown behaviour as today.
- A delegation's pre-child stage reaches the client in ACP form, live and on load, and lands on the tool call entry in the shared session core so every core-based client can show it.
- The child link is never lost because of ordering: tool call id late, session not open, or tool call in an older page.

**Non-Goals:**
- No global cap, no queue position on the wire (proposal Non-goals).
- No change to the delegate tool's result text or tool call status.
- No pending stage in ACP history replay (proposal Non-goals): replay reads the journal, where `queued` is never recorded.

## Decisions

### D1. One semaphore per parent session, created on demand

Replace `max_parallel: Arc<Semaphore>` with a `DelegationSlots` value: `parking_lot::Mutex<HashMap<String, Arc<Semaphore>>>` plus the configured size, kept as the validated `NonZeroUsize` (`DelegationSlots::new(NonZeroUsize)`), so a zero-permit semaphore that would hang every delegation cannot be built. `DelegationOrchestratorConfig::max_parallel_delegations` is the one source of the size: the orchestrator builds its slots from it instead of reading `settings.max_parallel` a second time. `DelegationSlots::for_session(parent_session_id) -> Arc<Semaphore>` returns the existing semaphore or inserts a new one with `max_parallel` permits. The spawned task acquires an owned permit from it exactly where it acquires one today, so `delegation.queue_wait`, the watchdog (`Each delegation has its own watchdog clock` starts at prompt hand-off) and the queue-closed failure path are unchanged.

Cleanup: after the delegation task ends and its permit is dropped, `DelegationSlots::release_if_idle(session)` removes the entry when `Arc::strong_count == 1` (only the map holds it) and `available_permits() == max`. Both checks run under the map lock, so a concurrent `for_session` either sees the entry before removal (and holds a clone, which keeps it) or creates a fresh one. Fairness across waiters of one session is Tokio's FIFO semaphore order, as today.

No code closes a slot semaphore (and none closed the old global one), so `acquire_owned` cannot fail. The task states that invariant with `expect` instead of keeping a "queue closed" failure branch that never runs; shutdown keeps cancelling queued tasks through `active_delegations` as today.

Alternatives considered:
- *Per-session counter plus a notify queue:* reimplements a semaphore.
- *Keep the global semaphore and raise the default:* keeps the cross-session stalls the user reported (they chose per-session).
- *Key by root session of a delegation tree:* would make nested delegates compete with their parent's slots and can deadlock a parent that waits on a child that waits on a slot. Keying by the immediate parent cannot deadlock this way.

### D2. Pre-child stage as `_meta` on the delegate tool call

In `AcpLiveEventTranslator::subagent_updates`, when the snapshot has no `child_session_id`, has a `tool_call_id`, is not finished, and the client advertised `subagents`, emit:

```json
{ "sessionUpdate": "tool_call_update", "toolCallId": "t2",
  "_meta": { "querymt": { "delegation": { "delegationId": "d2", "stage": "queued" } } } }
```

with no other fields, so the tool call's status and content are untouched. Only `queued` and `executing` are sent (stages after the fork travel in `subagent_update` as today). The translator remembers the last stage sent per delegation and does not repeat it. A shared helper `delegate_tool_call_update(snapshot) -> Option<SessionUpdate>` builds it for both the live path and the load snapshot (D3).

**Ending without a child.** A delegation can end before it forks: it fails, or is cancelled while it waits for a slot (stage `cancel_requested`, then `Cancelled`), or the orchestrator shuts down. `delegation_outcome_update` (the `failed` tool call status of adopt-acp-subagents-cursors-usage) needs a child and stays as it is. Instead, when the translator has sent a stage for the delegation and the snapshot now has no child and either a terminal state or a stage that is neither `queued` nor `executing`, it sends one last update with `"stage": null` and the same `delegationId`, then forgets the delegation. A `cancel_requested` stage before the child is treated as "ending": the client stops showing it as waiting at once. The load snapshot omits ended delegations (D3), so live and load both end with no stage.

**Wire form.** The stage strings are the serde form of `DelegationStage` (`serde_json::to_value`, snake_case), as `subagent_update`'s `_meta.querymt.stage` is, not hand-written literals. The keys (`delegation`, `delegationId`, `stage`) are constants in `querymt-agent-protocol-types` next to `QUERYMT_META_NAMESPACE`, read by both the runtime and the session core. The stage sits under its own `delegation` object rather than flat in `_meta.querymt` like `subagent_update`'s `stage`, because a tool call's `_meta.querymt` also carries `runId` and other tool-call keys, and the object says whose stage it is. The pending-stage mapping matches `DelegationStage` exhaustively, so a new stage has to be placed deliberately.

Alternatives considered:
- *A `subagent_update` before the child exists:* `subagent_update` is keyed by child session id; there is none yet, and inventing a placeholder id would break the "announce before the child speaks" contract.
- *Keep using `querymt/session/delegationUpdate` on the client:* scheduled for removal by `adopt-acp-subagents-cursors-usage`.
- *Mark the tool call `in_progress` until the child exists:* changes the delegate tool's status semantics, which the agent loop and other clients read; out of scope.

### D3. `delegateToolCallUpdates` in the load snapshot

`querymt-agent-protocol-types` `SessionLoadSnapshot` gains `delegate_tool_call_updates: Vec<SessionUpdate>` (serde `delegateToolCallUpdates`, `#[serde(default)]` so older snapshots without the key still decode, and always serialized, like `subagentUpdates`). `load_snapshot.rs` fills it from the merged delegation updates (journal + live, after `merge_live_delegations`) with D2's helper. This mirrors `subagentUpdates`: the same state in the form `session/update` carries, so the session core has one code path for both.

### D4. Announcement fix: mark a child announced only with its reference sent

`announced_children` keeps its role of "the child was introduced to this connection" (it also gates `snapshot_for_child` pre-announcements). Add `referenced_tool_calls: HashSet<(parent session id, tool call id)>`: the `session` reference is sent when the snapshot has both a child and a `tool_call_id` and `referenced_tool_calls.insert(tool_call_id)` is true, independent of whether the child was announced earlier. `forget_session` clears both for the session's delegations as it clears `announced_children` today.

This supersedes adopt-acp-subagents-cursors-usage design D6 ("When there is no `tool_call_id` (older events), no reference is sent"): the reference is still never sent before the announcing `subagent_update`, but it now follows as soon as a later event supplies the tool call id. This change archives before adopt-acp-subagents-cursors-usage (whose 4.6 and 4.7 wait for the desktop release), so its requirement stays ADDED, and adopt's D6 is amended to match.

### D5. Session core: stage field and deferred links

- `ToolCallEntry` gains `delegation_stage: Option<String>` (typeshare, serde `delegationStage`, `default`, `skip_serializing_if = "Option::is_none"`). `SCHEMA_VERSION` stays 2: the field is optional and old readers ignore it.
- `updates.rs` `tool_call_update` reads `_meta.querymt.delegation.stage` (a small reader next to `updates.rs` `querymt_meta`, which only reads string keys of a `ContentChunk`) and sets the stage; a `null` stage, `failed` status and `link_child_session` clear it. A stage that arrives after the child link is stale and ignored. `tool_call` (full replace) keeps the stage like it keeps `child_session_id`. One helper on the entry sets or clears the stage, used by the live update and by deferred links, so the "no stage once linked" rule lives in one place.
- `snapshot.rs`: after the replay, apply `delegateToolCallUpdates` through the same `apply_update` path as live updates (like `subagentUpdates`).
- Deferred links: `SessionCore` keeps `pending_links: BTreeMap<tool_call_id, PendingLink { child: Option<String>, stage: Option<String> }>` for summary `child_sessions` and `delegateToolCallUpdates` whose tool call is not in the store. `history_page` applies them after `store.prepend(page)`; applied entries are removed (`BTreeMap::extract_if`). A load rebuilds the map from its own snapshot.
- Live updates for tool calls outside the view: `tool_call_update` today creates an empty tool call for an unknown id, and `Store::prepend` keeps existing index slots, so a live stage or child reference for a delegate tool call outside the loaded window would add an empty row and hide the real call once its page arrives. A `tool_call_update` whose only content is the delegation `_meta` and/or `session` content, for an unknown id, instead updates `pending_links` (a live value replaces what the snapshot kept; a `null` stage removes the pending stage) and adds no entry. Pending links are applied whenever the tool call enters the view: after `store.prepend` in `history_page` and when a `tool_call` or a `tool_call_update` with other fields creates the entry. Updates with any other field keep today's behaviour.

### D6. Desktop pill states

`crates/querymt-gpui/src/session.rs` `ToolCall` gains `delegation_stage: Option<String>`, projected in `session/projection.rs` from the entry. `delegate_pill` picks one of three states:

```mermaid
stateDiagram-v2
    [*] --> Queued: stage queued, no child
    [*] --> Starting: stage executing, no child
    Queued --> Starting: stage executing
    Queued --> Linked: child linked
    Starting --> Linked: child linked
    [*] --> Inert: no stage, no child (old agent, ended in queue)
    Queued --> Inert: stage null (ended without child) or tool call failed
    Starting --> Inert: stage null (ended without child) or tool call failed
    Linked --> [*]
```

- *Queued:* `Clock` icon, `coder · queued`, muted, no hover. The tooltip says: "Waiting for a free delegation slot. This session runs at most `[agent.delegation] max_parallel` delegations at a time."
- *Starting:* `Hourglass` icon, `coder · starting`, muted, no hover.
- *Linked:* today's link.
- *Inert:* today's inert look.

Every non-linked state registers `on_mouse_down` and `on_click` handlers that call `cx.stop_propagation()` (as the fetch link does), so the header's `toggle_expanded` never runs from the pill. Copy and spacing follow the gpui-kit Design Guides, and the implementer reads them before building the pill.

Because the link now also arrives through the load snapshot and deferred links (D3–D5), a session that was not open when its child was created shows the link on open. No store-level buffering of updates for unopened sessions is added.

## Risks / Trade-offs

- [More delegations run at once across sessions, which means more provider load, rate-limit hits and CPU from parallel worktree provisioning] → Accepted by the user. A separate global cap can be added later without changing this per-session key.
- [Nested delegates each get their own slots, so fan-out grows with depth] → Unchanged in kind: delegates that may delegate were already bounded only by depth plus the shared pool. Documented in `delegation.md`.
- [Semaphore map entries leak if a task panics before `release_if_idle`] → Call `release_if_idle` from a drop guard held by the task, not at the end of the happy path.
- [Clients that do not understand `_meta.querymt.delegation` receive extra empty `tool_call_update`s] → They carry no fields, so ACP clients treat them as no-ops. They are only sent to clients that advertised `subagents`.
- [`adopt-acp-subagents-cursors-usage` 4.6 edits the same translator and snapshot] → This change uses neither removed surface. Whichever lands second rebases `subagent_updates` and `SessionLoadSnapshot`; the tasks note the overlap. This change archives first; adopt's design D6 is amended for D4.
- [Two `_meta` shapes for delegation stage: flat `_meta.querymt.stage` on `subagent_update`, nested `_meta.querymt.delegation.stage` on delegate tool calls] → Same stage vocabulary (serde form of `DelegationStage`) and shared key constants; the nesting is explained in D2.
- [A client keeps showing `queued` for a delegation that ended before its child] → D2's final `stage: null` update; covered live and in the live/load agreement test.

## Migration Plan

Config files need no edit. Behaviour changes on upgrade: sessions stop waiting for each other's delegations. The CHANGELOG entry under Unreleased marks this **BREAKING** and explains how to get a stricter limit (lower `max_parallel`). Rollback means reverting the runtime change; the additive wire fields are ignored by older desktops.
