# Design

## Context

See proposal.md, Why. This is how the code works today:

- **The timer is in the parent's wait loop.** `crates/agent-runtime/src/agent/execution/wait.rs` `transition_waiting_for_event` has one loop per wait policy. Only the `All` loop arms a `tokio::time::sleep(delegation_wait_timeout_secs)`, for the whole batch.
  - The deadline is reset only by `DelegationCompleted`, `DelegationFailed` or `DelegationCancelled`, whether from the live stream or from journal recovery (`DelegationRecovery`, `durable_wait_outcomes`). `match_wait_event` drops every other event kind.
  - Events of other sessions, including the delegate's, are skipped (`event.session_id() != env.session_id`).
  - On expiry, `cleanup_timed_out_delegations` moves every pending delegation from Running or Requested to Cancelled and emits `DelegationCancelRequested` and `DelegationCancelled` itself. The orchestrator's `DelegationCancelRequested` handler then cancels the child. This is a second cancellation protocol: every other cancel goes through the run's cancel token.
- **The orchestrator already owns each running delegation.** `crates/agent-runtime/src/delegation/core.rs` `DelegationOrchestrator` spawns `execute_delegation`, which calls `execute_delegation_inner_unboxed`.
  - The delegate's prompt is a `tokio::select!` between `session_ref.prompt_with_authority(..)` and `cancel_token.cancelled()`. The cancel arm cancels the child, transitions Running to Cancelled, resolves `DelegationCancellation`, emits `DelegationCancelled` and posts the worktree retention notice. It is the only place outside `wait.rs` that emits `DelegationCancelled`.
  - The child cancel is bounded: a local cancel is a `tell`, and a remote one uses a 10 s call timeout (`agent/remote/actor_ref.rs` `SessionActorRef::CONTROL`).
  - The orchestrator holds the root's `EventSink`; `EventSink::fanout()` gives the `EventFanout` it already listens on.
- **The delegate's events are on this node's fanout.** Local delegates emit through the shared `EventSink`. Remote delegates' events are re-emitted into it by `crates/agent-runtime/src/agent/remote/event_relay.rs`, through `EventSink::emit_durable_from_source` and `emit_ephemeral_relayed`. `EventFanout::subscribe` delivers every session's events as `Arc<EventEnvelope>`.
- **Pending user questions are already tracked.** `register_pending_permission` and `register_pending_elicitation` both write to the delegate agent's `pending_elicitations` map, and `elicitation::has_pending_elicitation_for_session` reports whether a session has one.
  - Each agent has its own map. For a local delegate it is reachable as `MemberAgent::as_local()` → `LocalAgentHandle::pending_elicitations()`.
  - A remote delegate's map is on the remote node and is not reachable here.
- **`tokio-stream` is already a dependency** of `querymt-agent-runtime` (`features = ["sync"]`, default features on, so `time` is enabled). `StreamExt::timeout(d)` yields `Err(Elapsed)` once when no item arrives within `d` after the previous item, and does not fire again until the next item arrives. It computes the deadline with `Instant::now() + d`, which panics if the addition overflows.
- **Configuration.** `crates/agent-runtime/src/config/delegates.rs` `DelegationSettings::wait_timeout_secs` (default 120, mirrored by `[quorum] delegation_wait_timeout_secs` in `config/quorum.rs`). `DelegationOrchestratorConfig::new` copies it for the orchestrator.
  - `AgentConfig` holds a second copy of `wait_policy`, `wait_timeout_secs` and `cancel_grace_secs`, set by `delegation/root.rs` and `delegation/member.rs`. Only `wait.rs` reads `delegation_wait_policy` and `delegation_wait_timeout_secs`. Nothing reads `delegation_cancel_grace_secs`; the orchestrator uses its own copy.

## Goals / Non-Goals

**Goals:**
- Decide when a delegate is stalled from the delegate session's events alone, inside the orchestrator, with one clock per delegation.
- Reuse what exists: the fanout subscription, `tokio-stream`'s timeout, the pending-question registry and the run's cancel arm. Add no state to `querymt-agent-services`.
- Remove the parent's timer, leaving one cancellation protocol.
- Give a timed-out delegation a precise reason, carried in the durable event, so live and journal-recovered waits report the same text.

**Non-Goals:**
- A second limit for long operations, or a total-runtime cap (see proposal, Non-goals).
- Persisting the reason in the `delegations` table. The durable `delegation_cancelled` event in the event journal is the record, so no schema migration is needed.
- Restructuring the parent's wait loops beyond removing the timer.

## Decisions

### 1. The watchdog is a filtered event stream with a timeout

`crates/agent-runtime/src/delegation/watchdog.rs` (new) has one `pub(crate) async fn stalled(..) -> StallReport`. It takes a fanout receiver, the child session id, the limit and, for a local delegate, the delegate's pending-question map.

```rust
let events = BroadcastStream::new(rx)
    .filter(|item| item.as_ref().map_or(true, |ev| ev.session_id() == child))
    .timeout(limit);
```

| Item | Effect |
|---|---|
| a child event | remember its `tag()` and time |
| a lag error | nothing: events were produced, and the timeout restarts as for any item |
| `Elapsed` | if the delegate is waiting for the user, continue; otherwise return the `StallReport` |
| end of stream (fanout dropped) | stay pending forever, so the prompt arm decides the outcome |

- **Waiting for the user.** The delegate counts as waiting when its pending-question map has an entry for the child session, or when the last child event was `PermissionRequested` or `ElicitationRequested`.
  - The map is authoritative for local delegates, and a broadcast lag can't affect it.
  - The last-event check covers remote delegates, whose map is not reachable. While a tool waits for an answer the delegate emits nothing else, so the request is normally the last event.
  - After an `Elapsed` that is skipped, `Timeout` stays quiet until the next child event. That event is normally the answer, so the clock restarts from it, as the spec requires. No extra timer is needed for the pause.
- **The limit.** `DelegationOrchestratorConfig::new` converts `wait_timeout_secs` once into `wait_timeout: Option<Duration>`: `0` becomes `None`, and anything else is capped at `MAX_WAIT_TIMEOUT` (one year) with `min`. The cap matters because `Timeout` adds the duration to `Instant::now()` without a checked add. With `None`, no watchdog is created and the stop future (Decision 2) waits only for the cancel token.
- **Subscription timing.** The receiver is created before the prompt is sent, so the delegate's first event can't be missed. Time before that is not watched (proposal, Non-goals).
- **Cost.** Each running delegation receives every session's events and drops the ones that aren't its child's. Envelopes are `Arc`s, so a dropped event costs a reference-count bump and a string compare. Running delegations are bounded by `max_parallel` (default 5).

`StallReport` holds the limit, the last event's tag and the time since it. When there was no child event, it holds the time since the watch started. Its `Display` is the reason text, in one format:
- `no delegate activity for 600s (wait_timeout_secs = 600); last event tool_call_start 600s ago`
- `no delegate activity for 600s (wait_timeout_secs = 600); no event since the prompt was sent`

The tag is that of the child's last event, whatever it is. A real tool call emits `progress_recorded` and, unless the tool is read-only or the snapshot policy is `none`, `snapshot_start` after `tool_call_start` and before the tool runs, so a silent `shell` call reports `last event snapshot_start` (DEV-7).

A limit with a fractional part (only possible through the test seam of Decision 6) prints it, for example `0.3`; the silent time is rounded to whole seconds from one second up and printed with one decimal below that (DEV-2).

Alternatives considered:
- *A per-session fold in `EventFanout`, with a second limit for open operations.* That design is lag-free and detects a stall between operations sooner, but it needs a keyed map of open operations, compaction and snapshot tracking, a registry with RAII handles, a second config key and an audit of every silent phase. The user chose the smaller design.
- *A hand-written `sleep_until` loop.* It is the same logic as `Timeout`, plus a resettable `Sleep` and its overflow handling.
- *Watchdog crates* (`tokio_util_watchdog`, `nano-watchdog`, `task-watchdog`). They detect stalled runtimes, OS threads or embedded tasks, not silence in an event stream.
- *Keep the timer in `wait.rs` and reset it on child events.* It still has no watchdog when nobody waits (suspended delegations, `any` after its first result), and it keeps one deadline per batch.
- *A heartbeat event emitted by the delegate.* Redundant with the existing events, it needs a wire change, and it would show a session as alive while its turn is stuck awaiting a provider.

### 2. The run's cancel arm also ends on a stall

In `execute_delegation_inner_unboxed`, the prompt's `tokio::select!` keeps two arms:

- the prompt;
- a stop future that resolves to `StopCause::Requested` when `cancel_token` is cancelled, and to `StopCause::Stalled(StallReport)` when the watchdog reports. It polls the token first, so a requested cancellation never carries a stall reason.

The existing cancel arm body stays where it is and runs for either cause. The only differences are that it puts `cause.reason()` into `DelegationCancelled`, and that it logs a failed child cancel instead of discarding it.

- The outer select is `biased;` with the prompt first, so a prompt that finishes in the same poll as the deadline keeps its result. It lives in a small helper, `prompt_or_stop`, that returns `Ok(prompt result)` or `Err(StopCause)`; the cancel arm body stays in place in `execute_delegation_inner_unboxed` under `Err(cause)`. The helper makes the ordering unit-testable with ready futures (DEV-1).
- A stall is logged once at `warn`, with `tracing` fields for the delegation id, child session id, limit and silent seconds.
- `StallReport` and `StopCause` are `pub(crate)`.

Alternative: a third select arm and a `cancel_running_delegate` helper shared by two arms. The helper would take the context, the session reference, the target, three ids and the child workspace. One arm with a cause needs no extraction.

### 3. Cancellation carries a reason in the durable event

- `AgentEventKind::DelegationCancelled` gains `#[serde(default, skip_serializing_if = "Option::is_none")] reason: Option<String>`, with a doc comment. It's `#[typeshare]`, so querymt-gpui is compile-checked. Patterns that don't need the reason match `{ delegation_id, .. }`.
- In `wait.rs`, `WaitEventOutcome::Cancelled` gains `reason: Option<String>`, filled by `match_wait_event`. `durable_wait_outcomes` goes through the same function, so live and recovered outcomes read the same. `format_wait_outcome` and `format_wait_all_item` print the reason when there is one.
- The worktree retention notice the cancel arm already emits is kept, so the planner still learns where partial work lives.

Alternative: report a watchdog stop as `DelegationFailed` with an error. Status `cancelled` is what the incident already produced. `fail_delegation` also runs failure hooks and handling meant for delegate errors, and existing reopen and handoff logic treats `cancelled` as resumable (`wait_timeout_cancellation_resolves_child_and_preserves_reopen`).

### 4. The parent's wait loop loses its timer

In `wait.rs`:
- The `sleep`, its arm, `timeout_secs` and the reset logic in the `All` loop are removed. Both loops then end only on outcomes, steering or cancellation.
- `cleanup_timed_out_delegations` and its re-export in `execution/mod.rs` are removed. The run's cancel arm is then the only emitter of `DelegationCancelled`.
- The comments that describe the timeout (above `wait_for_pending_steering` and in the `All` loop) are removed or reworded.

Outside `wait.rs`:
- `AgentConfig::delegation_wait_timeout_secs` and `AgentConfig::delegation_cancel_grace_secs` are removed with their builder methods. `delegation/root.rs` and `delegation/member.rs` stop setting them. `delegation_wait_policy` stays, because the parent's loop reads it.
- The comment on `DelegationCancellation::resolve_if_cancelled` names timeout cleanup as its reason. It is reworded: the function is still needed for shutdown and for a run aborted after the cancel grace period.

### 5. Configuration: same key, new meaning and default

- `wait_timeout_secs` keeps its name and type. The user chose this over a rename on 2026-12-03, so existing configs load unchanged.
- Its doc comment, which is also its JsonSchema description, says it is the longest a running delegate may stay silent before its delegation is cancelled, that waiting for a user answer does not count, and that `0` turns it off.
- The default rises from 120 to 600 in `DelegationSettings::default()` and in `config/quorum.rs` `default_delegation_wait_timeout_secs`. The `[quorum]` default must match because `config/tests.rs` compares a translated quorum config with its `[agent]` equivalent. 600 s catches a stall within 10 minutes and survives the incident's 6-minute silent `sleep 400`.
- `coder_delegate.toml` and `coder_team.toml` set `2400`, which was a total-time budget. It becomes `600`. `coder_agent.toml` and `learning_pair.toml` keep their values.

### 6. Tests

- The watchdog's unit tests run on a paused clock and drive a real `broadcast` channel, publishing synthetic envelopes and advancing time explicitly. They have no I/O, so auto-advance cannot fire early.
- The integration tests set `wait_timeout` on the orchestrator config as a `Duration` below one second. `DelegationOrchestrator::new` takes whole seconds from `DelegationSettings`, so the harness sets the field directly, through `DelegationOrchestrator::with_wait_timeout` (`pub(crate)`, compiled under `test` and the `test-support` feature, because `test_utils` is built with that feature in downstream crates) and `TestHarness::new_with_watchdog(members, workspace, settings, wait_timeout)`. The watchdog integration tests reuse `delegation::handoff_tests` helpers, widened to `pub(crate)` (DEV-4, DEV-6). The seconds in the spec scenarios illustrate the ratios, not test durations.
- Each spec scenario has one test. Scenarios about when the watchdog fires belong to the unit tests. Scenarios about wiring (status, worktree, queueing, batches, wait policies, the reason on the event) belong to the integration tests.

### Flow

```mermaid
flowchart LR
    subgraph ORCH["agent-runtime: delegation/core.rs and watchdog.rs"]
        INNER["execute_delegation_inner_unboxed"]
        WD["watchdog::stalled: filter by child, then timeout"]
        PEND["has_pending_elicitation_for_session"]
        STOP["stop arm: cancel requested or stalled"]
        RES["DelegationCancellation::resolve"]
        INNER --> WD
        WD -->|"on Elapsed"| PEND
        INNER --> STOP --> RES
    end

    subgraph FAN["agent-services: EventFanout (unchanged)"]
        PUB["publish_with_context"]
    end

    subgraph WAIT["agent-runtime: execution/wait.rs"]
        TW["transition_waiting_for_event, no timer"]
        MWE["match_wait_event, carries the reason"]
        TW --> MWE
    end

    PUB -->|"subscribe"| WD
    WD -->|"StallReport"| STOP
    STOP -->|"DelegationCancelled with reason"| PUB
    PUB -->|"subscribe"| TW
    INNER -->|"prompt_with_authority"| CHILD["delegate session"]
    CHILD -->|"events, local or relayed"| PUB
```

```mermaid
sequenceDiagram
    participant P as Parent wait loop
    participant R as Delegation run
    participant W as Watchdog stream
    participant F as EventFanout
    participant C as Delegate session

    R->>F: subscribe
    R->>C: prompt_with_authority
    C-->>F: ToolCallStart, ProgressRecorded, SnapshotStart (shell)
    F-->>W: child events, timeout restarts
    Note over C: the tool hangs, no further events
    W->>W: Elapsed after wait_timeout
    W->>W: not waiting for the user
    W-->>R: StallReport
    R->>C: cancel
    R->>R: Running to Cancelled, resolve child
    R->>F: DelegationCancelled with reason
    F-->>P: outcome "cancelled: reason"
    P->>P: inject the wait message
```

## Risks / Trade-offs

- [One limit for everything: a tool call that is silent for longer than `wait_timeout_secs` is cancelled even when it is working] → The default is 600 s, and users with longer silent builds or benchmarks raise it. The reason names the key and the last event, so the cause is visible. A separate operation limit is a possible follow-up (proposal, Non-goals).
- [A delegate stuck between operations is caught only after the full limit, up to 10 minutes by default] → Accepted for the smaller design.
- [Changed behaviour under `wait_policy = "any"`: delegations that were never timed out can now be cancelled] → It is the bug being fixed, and the default rises to 600 s for that reason. Marked BREAKING, with a CHANGELOG entry.
- [A remote delegate waiting for the user emits another event after its request, or a lag drops the request] → The last-event check misses it and the delegate can be cancelled while the user decides. Local delegates are not affected, because the registry is checked. Mirroring remote pending questions is a possible follow-up.
- [A lag drops the child's events while it is active] → A lag is treated as activity, so the clock restarts. The worst case is a later cancellation, never an early one.
- [A delegation that no orchestrator claims stays `requested`, and an `all` wait for it no longer ends by itself] → Known limit (proposal, Non-goals). It happens when the session is not bound to a profile, or when the orchestrator's delegation channel lags past a `DelegationRequested`. The user can cancel the delegation or the run.
- [The relay to a remote delegate drops and no events arrive] → The watchdog cancels after the limit, same as a stall. The reason says "no delegate activity", which is true from this node's view.
- [A delegate stuck in a busy loop that keeps emitting events is never cancelled] → Out of scope (no total-runtime cap). A delegate's `max_steps` limit, when configured, still applies, and the user can still cancel.
- [Older clients (querymt-desktop) see an unknown `reason` field on `delegation_cancelled`] → It's an additive optional field and typeshare consumers ignore unknown fields.

## Migration Plan

- No database migration, and no config key change.
- Users who relied on `wait_timeout_secs` as a total-time budget (for example `2400`) should lower it to the longest silence they expect, `600` for most setups. Users whose delegates run tools that are silent for more than 10 minutes should raise it.
- Rust callers drop `with_delegation_wait_timeout_secs` and `with_delegation_cancel_grace_secs` and set the values in `DelegationSettings`.
- Rollback: revert the change. Journal events with a `reason` still load on the old build, because the event type does not reject unknown fields.
