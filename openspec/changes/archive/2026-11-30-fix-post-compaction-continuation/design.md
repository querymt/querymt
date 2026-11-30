# Design

## Context

The motivation is in proposal.md (Why). The incident evidence is in planner `01a2258d-…` and its delegates `01a22609-2e9a-…` (delegation 112) and `01a22679-4caf-…` (delegation 121), and in session `019cdd8e-…`: `llm_request_start message_count=2` directly after `compaction_end`, then `invalid_request` "must end with a user message". Both delegates stored `compaction_request (U)`, `compaction (A)`, `tool_baseline (U)`, then an Assistant `turn_snapshot_patch` record.

The current flow:

```mermaid
flowchart TD
    BR[Run::before_request<br/>stage.rs] --> SS[TurnStack::step_start]
    SS -->|"ContextTurn::on_step_start<br/>trigger A (notices still queued)"| ST[Run::stopping]
    SS -->|Proceed| PMR[prepare_model_request<br/>execution/mod.rs]
    PMR --> SPN[store_pending_notices<br/>one user message]
    SPN --> TBL[transition_before_llm_call<br/>transitions.rs]
    TBL -->|"estimate ≥ window<br/>trigger B (notices already stored)"| ST
    TBL --> CM[CallModel]
    ST --> RAC[maintenance::run_ai_compaction]
    RAC --> CHW[compact_history_with<br/>commit request+summary,<br/>commit repo cards separately]
    RAC -->|"BeforeRequest, nothing queued"| BR
    EN[Run::ending / stopping<br/>Stop hook, task guard] -->|queue_notice + BeforeRequest| BR
```

Facts the design relies on:

- `Turn::pending_notices` (`agent/execution/turn.rs` `Turn`) is the run's queue. `store_pending_notices` (`agent/execution/mod.rs`) writes it as one user message. `HookCx::checkpoint`/`rollback` (`middleware/middleware_driver.rs`) truncate the queue by length.
- `project_request` (`agent-core/src/projection.rs`) never sends a `ToolBaseline` as a message. A baseline stored after the summary therefore leaves the request ending on the summary, although the last stored message has role User. Checks on the stored history must skip tool records, not look at the role.
- Undo/redo snapshot records (`TurnSnapshotStart`/`TurnSnapshotPatch`) bypass the run's history (`TurnEnv::store_snapshot_record`) and are dropped from every effective-history load (`filter_to_effective_history`). They are never seen by the helpers below as long as those read run or effective history.
- `store_pending_notices` documents that a notice message may follow another user message (after a tool batch) and that providers needing strict alternation merge adjacent user messages.
- Four call sites each decide what the next request follows, each with its own skip rules:
  - `context_hook_trigger` (`transitions.rs`)
  - `tool_history::resolve` (`last_real`, `change_allowed`)
  - `DelegationSummarizer::compaction_as_summary` (`delegation/summarizer.rs`)
  - the llama.cpp `add_generation_prompt` and Anthropic `flush` logic, which lives in the providers.
- Three summary producers exist:
  - `compact_history_with` (`agent/execution/maintenance.rs`): hooks, validation, active task, boundary commit;
  - `LocalAgentHandle::summarize_in_runtime` (`agent/handle/ext_worktree_ops.rs`): `SessionCompaction::process` + validation only;
  - `DelegationSummarizer::summarize`.
- `WorktreeOps::handoff_announced` (`agent-services/src/worktree/ops.rs`) summarizes, creates the successor, then seeds. The delegation path `begin_delegation_handoff` → `create_handoff_delegation_session` (`delegation/core.rs`, `agent/session_materializer.rs`) never seeds, and announces `summary_seeded: false`.

## Goals / Non-Goals

**Goals:**

- After an automatic compaction, the request shape is correct for every provider by construction. A runtime check catches any regression.
- One classification of "what the request follows", shared by the runtime call sites.
- One summary pipeline for compaction and handoff. Existing summaries are reused wherever they are current.

**Non-Goals:**

- Provider crates keep their own last-message logic. They work on `ChatMessage`, a layer below `agent-core`, and llama.cpp continuing an assistant message is legitimate there. No provider crate changes.
- No new configuration key. The continuation text is fixed and owned by the runtime, like the task-completion reminder.

## Decisions

### D1: Store the continuation as a notice, queued by automatic compaction only

`run_ai_compaction` queues `NoticeSource::Compaction` with a fixed `<system-reminder>` text ("continue the task from the summary above; the summary is a handoff from the earlier part of this run, not a user message") before returning `Stage::BeforeRequest`. This mirrors `Run::ending` (Stop hook, task guard) and the token-limit Stop hook in `Run::stopping`.

Alternatives considered:

- **Request-scoped tail only (not stored).** Rejected. The next stored message would be the assistant reply directly after the assistant summary, so every later request, and every reload, would carry two consecutive assistant messages. Storing the notice keeps "History sent in a run matches the stored session" true.
- **Queue it inside `compact_history_with`.** Rejected. Manual `/compact` ends the command, and the user's next prompt is the user turn, so a stored "continue" would come before an unrelated prompt.
- **Provider-level repair (append a user turn in Anthropic, or declare `assistant_prefill`).** Rejected. Each provider would invent text, and llama.cpp, OpenAI and Gemini would stay silently wrong.

`NoticeSource` is `#[non_exhaustive]` with `#[serde(other)] Unknown`, so the new `compaction` value loads in older builds and needs no migration.

### D2: Restored repository cards stay at the boundary

`compact_history_with` keeps committing restored repository cards as one user message right after the summary, for automatic and manual compaction alike. After an automatic compaction the queued notices (carried notices, mode reminder, continuation) follow as one more user message. The post-boundary shape is therefore `[request, summary, (cards), notices]`, and the request always ends on the notices.

Alternatives considered:

- **Queue the cards beside the notices so exactly one user message follows the summary.** Rejected. Cards are charged to the delivery budget and only a compaction re-selects them, so any exit before the next request (cancel, step-start stop, an error while preparing the request) would lose them for the rest of the epoch. Queued notices belong to one request; the cards belong to the epoch. The two-user-message shape it avoids is already allowed by the `store_pending_notices` contract, and the same shape occurs after every tool batch.
- **Merge into the previous stored user message.** Rejected, because `History::commit` is append-only and stored messages are never rewritten.

### D3: Carry unsent notices across the boundary

Before compacting, automatic compaction collects the `Notice` parts in harness-only user messages (notices and hook context only, the D4 definition) stored after the last assistant message. These are notices stored for a request that was never sent (trigger B), including the notices that follow restored cards when a run is compacted again before its next request. Hook-context parts are not collected. Cards are selected again only from the user's prompt and the enriched `index` calls in the history being compacted. A second compaction before the next request compacts `[request, summary, cards, notices]`, which holds neither, so the cards restored by the first compaction are not restored again. That is a known limitation of repository delivery and outside this change. After the boundary is committed, it queues the notices again in order, skipping:

- `AgentMode` notices, because the mode middleware re-derives them from the history and the queue;
- `Compaction` notices, because D1 queues a fresh one;
- any `(source, content)` pair already queued (trigger A keeps the queue as is).

Trigger A and trigger B then end in the same state. A Stop-hook reason reaches the model verbatim instead of paraphrased in the summary. The compaction request itself still sees those notices, as today.

### D4: One "what the request follows" helper (R1)

`agent-core::projection` gains `request_follows(history: &[AgentMessage]) -> RequestFollows`. It scans backwards over run or effective history (never raw stored history, which also holds snapshot records) and returns two views:

- `last`: the newest message that is not a tool record. Its kind is one of `Prompt`, `ToolResults`, `Notices` (a harness-only user message: notices or hook context), `CompactionSummary`, `AssistantReply { calls: bool }` or `Empty`.
- `answered`: the newest message that is neither a tool record nor harness-only. Its kind is one of the same set except `Notices`.

Users:

- `context_hook_trigger` maps `answered`: `ToolResults` → `after_tool_batch`, `CompactionSummary` → `after_compaction`, everything else → `user_prompt`. It is still read before notices are stored, but notices no longer matter to it.
- `tool_history::resolve`:
  - `last = AssistantReply { calls: true }` → no records;
  - `change_allowed` = `last` is user-side (`Prompt`, `ToolResults` or `Notices`).

  After D1, a tool change is allowed right after compaction.
- `DelegationSummarizer::compaction_as_summary` (B6) applies when `answered` is `CompactionSummary`, or is an `AssistantReply` whose only calls are `delegate` and whose previous answered message is the summary. It returns the latest compaction summary.
- Handoff reuse (D6) applies when `answered` is `CompactionSummary`.
- The stored-history check (D5 b) uses `last`, and both D5 checks use `request_follows` for their diagnostic.

### D5: Request-shape check in three layers, repair plus loud report

Each layer sits where the cause of a bad shape is known, so user code and internal bugs are treated differently.

**(a) Context hook replacement.** `HookEngine::run_context` (`hooks/engine.rs`) already rejects a replacement that fails `validate_message_projection`, `preserves_tool_identities` or `preserves_tool_changes`, and emits a control notice. It also rejects a replacement whose last message is not user-role when the input's last message was. A hook is user code: no assertion, the original messages are kept.

**(b) Stored history, before the request is prepared.** In `prepare_model_request`, right after `store_pending_notices`: when `request_follows(turn.history).last` is `CompactionSummary` or `AssistantReply { calls: false }`, the run

1. stores a `Compaction` continuation notice through the normal notice path, so stored history and reloads stay consistent;
2. logs `error!` with the session id and the classification;
3. emits `AgentEventKind::HookNotice { is_error: true }` so clients see the repair;
4. trips `debug_assert!`. After D1 this can only happen through an internal bug.

The check reads `last`, not the role of the last stored message, because a tool baseline stored after the summary is a User message that is never sent.

**(c) Outgoing request, after the tail.** In `transition_before_llm_call`, after `messages.extend(request_tail)` and next to `answer_unanswered_tool_calls`: when the last message is still not `ChatRole::User`, append a request-scoped continuation user message (never stored, after the cache hints so it carries none), log `error!` and emit the same error notice event. No assertion: after (a) and (b) this is unreachable, and it stays as the last line of defence. The repair is a pure function (`ensure_user_turn(&mut Vec<ChatMessage>) -> bool`) with its own unit tests.

Nothing extra is stored by (a) or (c), so "History sent in a run matches the stored session" still compares durable messages only.

Alternative considered: fail the run with a typed error. Rejected. That is exactly the failure mode that cost both delegations, and the codebase already handles the analogous invariant (unanswered tool calls) by repairing and making it loud. Visibility comes from the error event and the debug assertion in (b) instead.

```mermaid
sequenceDiagram
    participant S as Run::stopping
    participant M as run_ai_compaction
    participant C as compact_history_with
    participant Q as Turn queue
    participant P as prepare_model_request
    participant T as transition_before_llm_call
    S->>M: ContextThreshold (trigger A or B)
    M->>M: collect unsent notices (D3)
    M->>C: summarize + hooks + commit [request, summary]
    C->>C: commit restored repo cards (one user message, D2)
    C-->>M: Completed
    M->>Q: queue carried notices, Compaction notice
    M-->>S: BeforeRequest
    S->>P: step_start (mode reminder queued if due)
    P->>P: store_pending_notices → one user message
    P->>P: request_follows.last ends on summary/reply? (D5 b)
    P->>T: project + context hooks (D5 a) + tail
    T->>T: request ends with user? (D5 c; repair+report if not)
    T-->>S: CallModel
```

### D6: One summary pipeline for compaction and handoff (B5)

The middle of `compact_history_with` (pre hook, model or hook summary, validation, active-task section, post hook, final validation) is extracted into a `summarize_history` function. It takes:

- the messages;
- a `SummaryContext`: session id, turn id, cwd, permission mode, trigger, cancel token, ledger, active task, turn authority.

It returns `Blocked`, `PriceLimit` or `Summary { result, source }`.

- `compact_history_with` keeps the event lifecycle and boundary commit around it.
- `summarize_in_runtime` calls it with:
  - `trigger = "handoff"`;
  - a fresh non-empty `turn_id` (a UUIDv7 for the handoff operation, the same on both hooks);
  - the previous owner's active task from its stored state;
  - the existing maintenance-cycle ledger and admin cancel token.

  It emits no compaction events on the previous owner, because no boundary is stored there.

Before calling it, `summarize_in_runtime` checks `request_follows`: when `answered` is `CompactionSummary`, it returns that summary without hooks or request.

`HandoffHost::summarize` (`agent-services/src/worktree/ops.rs`) maps `Blocked` to `WorktreeOpError::rejected("summary_blocked", reason)`. It runs before any session is created, so nothing needs undoing.

### D7: Delegation handoff seeds the latest compaction summary when the work is continued (B7)

A compaction summary is a handoff brief written for the agent that produced it: its Objective and Next steps are that agent's ("Implement tasks …"). Seeding it into a different agent's session after a completed delegation would hand a reviewer an implementer's instructions. In the incident planner 7 of the 9 `handoff_from` delegations were coder → reviewer after a completed delegation; only the two recoveries (114, 122) continued failed work with the same agent.

The previous owner is the session that owns the workspace when the handoff begins (after a review round this is the reviewer, not the delegation named by `handoff_from`). Seeding is **eligible** when the previous owner is a delegate session of this delegating session and either:

- its delegation record has status failed or cancelled; or
- its delegation's `target_agent_id` equals the new delegation's.

Otherwise the handoff behaves as today and announces `summary_seeded = false`.

When eligible, after `begin_delegation_handoff` and before the successor is created, the runtime reads the previous owner's effective history. This is free: the effective history starts at its last compaction.

When that history starts with a compaction pair, the runtime takes the summary. If messages other than notices and tool records follow it, the runtime appends one line: "The previous owner continued after this summary; its later edits are in this workspace."

`create_handoff_delegation_session` (`agent/session_materializer.rs`) stores the pair through `seed_summary_in_runtime`'s logic before the ownership commit, in the same order as `WorktreeOps::handoff_announced`. A seeding failure discards the pending successor and fails the delegation, through the existing failed-start path. `announce_handoff` receives `summary_seeded = true` in that case.

The delegation's own planning brief and prompt are injected after the seed. The delegate's first request is therefore `[compaction request, summary, …, prompt]` and ends on a user turn.

## Risks / Trade-offs

- [Hooks that match `trigger` exhaustively break on `after_compaction` or `handoff`] → Marked **BREAKING**. Documented in `docs/docs/agent/hooks.md` and the CHANGELOG.
- [Compaction hooks now run on handoff, so a blocking hook refuses handoffs that used to succeed] → This is intended (a redaction or block policy now applies everywhere). The refusal code `summary_blocked` carries the hook's reason.
- [D3 could store a notice twice if a middleware re-queues the same text] → Deduplication by `(source, content)` against the queue. There are tests for Stop hook, task guard and mode reminder.
- [D5 hides a future bug in release builds] → Layer (b) logs `error!`, emits an error notice event clients show, and trips `debug_assert!`, which fails tests and debug runs. Layer (c) logs and emits the same event.
- [D5 (a) rejects a context hook that deliberately ends on an assistant message (prefill)] → Prefill is not a QueryMT feature (proposal Non-goals). The control notice names the reason.
- [Two consecutive user messages after a boundary with restored cards] → Already the documented notice contract and the normal shape after a tool batch.
- [A seeded summary in a delegation handoff can be stale] → It is labeled when work followed it (D7). The worktree holds the real state, and the delegation prompt still tells the delegate to inspect `git status`.
- [A same-agent successor after a completed delegation gets the previous objective] → Same agent, same role; the delegation prompt that follows the seed states the new objective.
- [A run cancelled between compaction and its next request drops the queued notices] → This matches today's queue semantics ("nothing is stored for a request that is never sent"). Restored cards are already stored (D2), and the next run's prompt is the user turn.

## Delivery order

Task groups 1–3 (D1, D3, D4, D5, and D2's tests) land first as their own PR: they fix the incident and carry only the `after_compaction` breaking change. Groups 4–6 (D6, B6, D7) follow, with the hook breaking changes and `summary_blocked`. Nothing in groups 1–3 depends on 4–6.

## Migration Plan

- No DB migration. The new notice source `compaction` is additive, and older builds load it as `unknown` while still sending its text.
- Rollback: older builds keep working on sessions with stored `compaction` notices and seeded delegation-handoff summaries. Both are ordinary stored parts.
