# Design

## Context

See proposal.md for motivation. This section records what was measured and how the write path works today.

This change shipped the measurement tooling (D1) and the session key lookup (D5) only. Event grouping (D2, D3, D4 and the grouping parts of D6) was designed but not built; see "Decision record: grouping not built". Sections marked "Not built" stay as the record for a later attempt.

### Measurements

Taken on 2026-12-23 from a live debug `qmtcode` (`--api --mesh`, three sessions running) by reading `~/.qmt/sessions.db` and its `-wal` file read-only. Nothing was written to that database. The windows are short and come from one machine; they show the mechanism, not a benchmark.

| Measure | Value |
|---|---|
| Journal events in a 70 s window | 135 |
| Commits in that window | 147 (1.09 per event) |
| Of those: stored messages / progress entries | 26 / 23, one commit each |
| Commits left for the 135 events | at most 98, so at least 1.4 events per commit |
| Log pages written | 1156 (4.65 MB), 7.9 per commit |
| Distinct pages in one log cycle of about 1000 pages | about 200 |
| Log written per event | 34.5 KiB for about 300 bytes of payload |
| Commits that rewrite the `sqlite_sequence` page | 75% |
| Commits that rewrite the `journal_sessions.public_id` index page | 64% |
| Durable events per model request (last 200k events) | 13.6 |
| Log restarts since the log file was created (2026-11-21) | 9365, so at least 36 GiB of log |

The most common commits held 5 pages (one event: table leaf, two index leaves, `sqlite_sequence`, the `journal_sessions` index) and 3 pages.

Two limits of these numbers:

- The process I/O counter (`proc_pid_rusage`, bytes written) reported 2.6 MB for the same 70 s in which 4.65 MB of log pages were written. The two do not agree, so the share of the process's total writes that is SQLite is not known. Log pages are used as the metric because they are exact and reproducible; they are not a measurement of physical SSD writes.
- No baseline without `querymt-gpui` attached was taken. The desktop client itself wrote 1.6 MB in two hours, so it is not a direct source.

### Current write path

| Stage | Today | Code |
|---|---|---|
| Emit, not awaited | `SessionEventStream::emit` queues the event to the session's writer | `crates/agent-services/src/session_event_stream.rs` `SessionEventStream::emit`, `enqueue` |
| Emit, awaited | `emit_persisted` and `emit_persisted_announced` queue it with a reply channel | same file; callers are `AccountingRecorder` (`llm_attempt_started`, `llm_attempt_settled`) and `KernelContext::emit_event_persisted` |
| Batch | `run_writer` takes the first message, then drains whatever is already queued with `try_recv`, up to `BATCH_LIMIT` (64). It never waits. | same file, `run_writer` |
| Persist | one `IMMEDIATE` transaction per batch, one savepoint per event | `crates/agent-sqlite/src/session/sqlite_storage/event_journal.rs` `insert_batch`, `insert_journal_event` |
| Session key | `INSERT INTO journal_sessions ... ON CONFLICT (public_id) DO UPDATE SET public_id = excluded.public_id RETURNING id` on every event | `insert_journal_event` |
| Publish | after the batch commits, in `session_seq` order; ephemeral events behind an unpublished durable event wait in `State::ready` | `State::complete` |
| Other writes | messages and progress entries are separate storage calls with their own transactions on the same connection | `crates/agent-sqlite/src/session/sqlite_storage/session_store.rs` `add_message`; `crates/agent-services/src/session/runtime.rs` `record_progress` |
| Connection | one `Mutex<Connection>`, WAL, `synchronous=NORMAL`, default `wal_autocheckpoint` (1000 pages) | `crates/agent-sqlite/src/session/sqlite_storage/mod.rs` `configure_journal_durability` |

The turn loop awaits a storage write, a tool or the provider between most emits, so when the writer wakes it usually finds one event, sometimes two: the window above averaged about 1.4 events per commit. Batching as shipped mainly helps bursts, which is what `event_emit` measured.

The order of a model step in the code, which the reference step in D6 follows:

| Step | Awaited by its producer | What follows before the next emit | Code |
|---|---|---|---|
| `llm_attempt_started` | yes | request dispatch | `crates/agent-services/src/accounting/recorder.rs` |
| `llm_request_start` | no | the provider call | `transitions.rs` `transition_call_llm` |
| `llm_attempt_settled` | yes | nothing | `recorder.rs` |
| `llm_request_end` | no | a progress entry (removed by `reduce-agent-harness-overhead` group 7), then `add_message` | emitted in `transition_call_llm`; the entry and the message are written in `transition_after_llm` |
| `assistant_message_stored` | no | not checked | `transition_after_llm` |
| `tool_call_start` | no | a progress entry (same), then the tool | `tool_calls.rs` `execute_prepared_inner` |
| `tool_call_end` | no | the next call, or `store_all_tool_results` | same function |
| one result message for the whole batch | | | `tool_calls.rs` `store_all_tool_results` |

`transitions.rs` and `tool_calls.rs` are in `crates/agent-kernel/src/agent/execution/`.

## Decision record: grouping not built

At the gate (task 2.1) on 2026-12-23 the user decided not to build event grouping.

**The sample.** Taken by the user on their running instance, after group 1 of this change and group 7 of `reduce-agent-harness-overhead` had shipped:

`wal_watch: 60.0 s, 70 commits, 631 pages, 2538.8 KiB, 9.0 pages/commit, 0 log restarts`

**The comparison**, per minute, against the baseline in Measurements (70 s window, scaled):

| Measure | Baseline | Sample | Change |
|---|---|---|---|
| Commits | 126 | 70 | -44% |
| Log pages | 991 | 631 | -36% |
| Log size | 3987 KiB | 2539 KiB | -36% |
| Pages per commit | 7.9 | 9.0 | |

**Limits.** Whether the load of the two windows was comparable is not known: the baseline had three running sessions, and the number of sessions and the activity in the sample were not recorded. Both are single one-minute windows from one machine. The drop cannot be split between group 1 (session key lookup), group 7 of `reduce-agent-harness-overhead` (fewer events and progress entries) and a difference in load. Log size is pages times the 4120-byte log frame (4 KiB page plus 24-byte header), so it falls exactly as the page count does; the 4.65 MB of Measurements is 4651 KiB (1156 frames), which is 3987 KiB per minute (about 4.0 MB in the same units, 4.1 MB in decimal), and the sample's 2539 KiB is 2.6 MB in decimal.

**What grouping could still save.** At best the 74.5% of task 1.4 (35 of 47 pages for the reference step), which is about 160 of the 631 pages (0.65 MB) per minute. This is an estimate: it assumes the whole sample has the commit mix of the reference step, which was not checked. The rise from 7.9 to 9.0 pages per commit suggests, but does not prove, that larger commits such as stored messages now make up more of what remains; grouping does not reduce those.

**The decision.** The offered options were stop (recommended), continue, or sample again. The user answered "Stop here (Recommended)", described as: "Leave grouping unbuilt. The remaining volume is small for an SSD, and the best-case saving is modest for the added delay, crash window and writer complexity. I record the sample and decision in the change and close it with what has shipped."

**Consequences.** Groups 2 to 5 of the plan are not built (tasks.md, "Not built"). The `session-event-stream` delta spec and the grouping requirements of `session-storage-write-volume` are removed, so archiving puts only the append requirement into the main specs. D2, D3, D4 and the grouping parts of D6 below are kept, marked "Not built". The stop-rule test `reference_step_pages_grouped_vs_today` stays as the evidence behind D6.

## Goals / Non-Goals

**Goals:**

- A measurement of write volume by an exact, repeatable metric (shipped: D1).
- Fewer rows modified by an append to a known session (shipped: D5).
- No change to ordering, to what is stored, or to the persisted-before-published rule.
- Evidence on what grouping would save before the writer is touched (shipped: the stop-rule test of D6). Fewer log pages per model step through grouping was a goal of the original plan and is not built.

**Non-Goals:**

- Physical SSD write accounting. The metric is log pages.
- Any change to the `EventJournal` trait, the schema or connection pragmas.
- The items listed under Non-goals in proposal.md.

## Decisions

### D1. Metric: commits and pages read from the write-ahead log

A log reader in `querymt-agent-sqlite` (`test-support` feature, next to `TestStorage`) parses `<db>-wal`: the 32-byte header (page size, salts), then 24-byte frame headers. A frame whose salts match the header is valid; a frame whose database-size field is non-zero ends a commit. It returns commits, pages and distinct page numbers.

A test that measures turns auto-checkpoint off on its connection (`PRAGMA wal_autocheckpoint = 0` through `SqliteStorage::conn_for_test`), so the log holds the whole run.

The example `crates/agent-sqlite/examples/wal_watch.rs` uses the same reader to sample a live database for N seconds and print commits, pages, KiB and pages per commit. It opens only the `-wal` file, read-only, and tracks log restarts by the header's checkpoint sequence.

*Alternatives:* `PRAGMA wal_checkpoint` reports pages but not commits. A commit hook needs rusqlite's `hooks` feature and counts only one connection. The process I/O counter is not reproducible and disagreed with the log (see Context).

### D2. Group window in the per-session writer (Not built)

*Not built: the user decided at task 2.1 not to build grouping (see "Decision record: grouping not built"). Kept as the record for a later attempt.*

`run_writer` keeps its structure. After it has taken the first message and drained the queue, it commits at once when any of these holds, and otherwise waits:

- a queued write has a reply channel (an awaited emit),
- a `WriterMsg::Flush` was received,
- `BATCH_LIMIT` writes are queued,
- the stream was nudged (D3),
- the channel closed.

Waiting means: `select!` on the next message, the nudge, and a deadline of 50 ms after the first queued write of this group was received. A new message is added to the queue and the conditions are checked again. The deadline is fixed by the first write, not extended by later ones, so the added delay of any event is at most 50 ms.

```mermaid
sequenceDiagram
    participant T as Turn loop
    participant W as Session writer
    participant J as Journal (SQLite)
    participant F as Fanout
    T->>W: llm_request_end (not awaited)
    Note over W: window opens, deadline = now + 50 ms
    T->>J: add_message assistant (own transaction)
    T->>W: assistant_message_stored (not awaited)
    T->>W: tool_call_start (not awaited)
    T->>W: tool_call_end (not awaited)
    T->>J: add_message tool results (own transaction)
    T->>W: llm_attempt_started (awaited)
    Note over W: awaited write ends the window
    W->>J: one transaction, 5 events
    J-->>W: committed
    W->>F: publish 5 events in session_seq order
    W-->>T: reply for llm_attempt_started
```

The window is a constant, `GROUP_WINDOW = 50 ms`, next to `BATCH_LIMIT`. `SessionEventStream::open` takes the production value; a crate-private constructor takes a window so tests and the bench can run with 0 (today's behaviour) and other values.

*Why 50 ms.* The gaps to bridge are storage writes between emits, which take about a millisecond. A longer window does not group more, because awaited accounting events end the window at every model request and tool runs are usually longer than any tolerable window. 50 ms is below what a user notices on a tool-call card. The bench of the dropped plan (group 4) was to measure 0, 25, 50 and 100 ms.

*Alternatives:*
- *Connection-level deferred commit* (keep one transaction open across all storage calls and commit on a timer). It would also group messages, but it holds the database write lock for the whole window, which blocks other processes on the same file, it conflicts with the explicit `IMMEDIATE` transactions used throughout `querymt-agent-sqlite`, and it weakens the accounting rule that an attempt start is committed before the request is sent.
- *Explicit batching in the turn loop.* Touches every emit site and misses emitters outside the loop.
- *A configuration key.* Not asked for, and each key costs schema, parse tests and docs. The constant can become a key later without changing the mechanism.

### D3. Streamed output ends the window (Not built)

*Not built: depends on D2. Kept as the record for a later attempt.*

`SessionEventStream::emit_ephemeral_numbered` notifies the writer (a `tokio::sync::Notify` in `Shared`) when the event is an `AssistantContentDelta` or `AssistantThinkingDelta` and it was held behind an unpublished event. The writer then commits what it has. Other ephemeral kinds do not nudge; they wait for the window like the durable event before them.

This keeps threshold T2 of `ordered-session-events` (paced ephemeral p99 at most 1 ms) for streamed text. In practice the first delta arrives hundreds of milliseconds after `llm_request_start`, when its window has already ended, so the nudge matters for bursts and for the bench.

A permit left by a nudge that arrives while the writer is not waiting ends the next window early once. That costs one ungrouped commit and is accepted.

*Alternative:* nudge on every ephemeral kind. Rejected: runtime-state events follow durable events often and would end most windows.

### D4. Reads flush first (Not built)

*Not built: only needed with D2. Kept as the record for a later attempt. Its task 3.4 belongs to the dropped plan.*

A waiting event is not in the journal yet, so a reader that goes to the journal directly could miss up to 50 ms of events. `EventSink` gains `flush_session(session_id)`, which flushes the session's stream if one is registered and does nothing otherwise (it never creates a stream), and `flush_all_sessions()` for readers that are not scoped to one session.

Client-facing readers call it before reading: the history window (`crates/agent-services/src/session/history_window.rs` `read_window`, `summarize_history`), the turn preview (`session/turns.rs` `last_turn_preview`), the stdio full load (`crates/agent-acp/src/stdio.rs`, the `load_session_stream` call), and the export routes (`crates/agent/src/server.rs`, before `sft::preview_export` and `sft::export_all_sessions`). Task 3.4 lists every non-test caller of `load_history_page`, `load_session_stream`, `load_session_page`, `load_session_page_before` and `preview_tail` and records for each whether it flushes or why it need not.

Readers that need no flush: lag and gap recovery (`crates/agent-acp/src/delivery.rs`) reads only published events, and published implies committed. `GetEventStreamSince` pages served to other nodes are followed by live relay. The accounting projection reads its own awaited events.

*Alternative:* flush inside the journal implementation. Rejected: the SQLite journal does not know the streams, and the dependency would point upward.

### D5. Session key lookup reads first (Shipped, group 1)

`insert_journal_event` resolves `session_ref` with `SELECT id FROM journal_sessions WHERE public_id = ?1` and runs the upsert only on a miss, as `content_store::blob_id` already does for shared content. Both statements run inside the caller's `IMMEDIATE` transaction, so there is no race. The upsert stays for the miss, so a row another connection inserted still yields its id.

### D6. Reference step and thresholds (W1 shipped as evidence; the rest Not built)

Shipped: the stop-rule test `reference_step_pages_grouped_vs_today` (task 1.4) and threshold W1, which measured run A (today's writer) at 9 commits and 47 pages and run B (the six grouped commits) at 6 commits and 35 pages, 74.5% of A. Not built: the reference-step regression test through a grouped writer, W2, W3 and the replacement of T3. The spec scenario "Reference model step commits at most six times" was removed with the grouping requirements; the description below is the record for a later attempt.

The reference step was to be the one in that scenario. It follows the order in Context and models fast tools: both calls finish within the window. It is driven in a `querymt-agent-services` test through `SessionEventStream` and `SqliteStorage` on a database file in a temporary directory and measured with the log reader. The test does not depend on wall-clock speed: it injects a window far longer than the step takes and ends the step with a flush, which commits the last group exactly as the deadline would.

Expected commits: attempt start (1), request start ended by the first delta (2), attempt settlement (3), assistant message (4), result message (5), and the six remaining events when the window ends (6): request end, stored message, two starts, two ends.

When this was planned, today's writer had not been measured on this step (task 1.4 later measured 9 commits, see above). If every event committed alone it would take 11 commits. Task 1.4 measures it with a driver that lets the writer commit wherever the table in Context names an await, and leaves the two unchecked gaps (stored message to first start, one call's end to the next call's start) back to back, which favours today's writer. That driver is expected to give 9 commits.

Thresholds:

- **W1 (stop rule, task 1.4, shipped):** the reference step written as the 6 commits above takes at most 80% of the log pages that today's writer takes for it. It passed at 74.5%; the user then decided not to build grouping anyway (decision record).
- **W2 (Not built):** at most 6 commits for the reference step.
- **W3 (Not built):** `event_emit` on `file` storage keeps T1 (0 inversions), T2 (paced ephemeral p99 at most 1 ms), T4 (burst time at most the pre-change production row) and T5 (emit cost at most 10 µs) from the archived `ordered-session-events` design.
- **T3 would have been replaced** (Not built) for non-awaited events by the spec bound (50 ms plus the write). The last durable events of a paced turn have no delta after them and wait for the window, so their p99 rises to about 50 ms by design. Awaited events keep T3.

The estimate behind W1, from page counts that are themselves estimates: a one-event commit is about 4 pages after D5, the six-event commit about 6, a message commit about 8. Today, 7 to 9 event commits and 2 messages: 44 to 52 pages. Grouped, 3 x 4 + 6 + 16 = 34 pages, which is 65% to 77%. The upper end leaves little margin under W1. Messages are about half of what is left, which is why joining messages to event commits is named as the next lever in the proposal.

### D7. No schema or pragma change

No migration. Existing databases need no upgrade step. `journal_size_limit`, `synchronous` and `wal_autocheckpoint` are unchanged, and so is the requirement "Write-ahead log size is bounded".

### Affected code and builds

As shipped:

- `crates/agent-sqlite/src/session/sqlite_storage/event_journal.rs` (`insert_journal_event`), the `test-support` module (`read_wal`, `wal_path`, `WalStats`), `examples/wal_watch.rs`, and the tests in `sqlite_storage/tests.rs`.
- `crates/agent-services/src/session_event_stream.rs`: tests only (the stop-rule test of task 1.4). The writer is unchanged.
- `docs/docs/agent/session-storage.md` ("Measuring write volume") and `CHANGELOG.md`.

Not built (the plan for D2 to D4): `run_writer`, `Shared`, `emit_ephemeral_numbered` and the constructors of `session_event_stream.rs`, `event_sink.rs` (`flush_session`, `flush_all_sessions`), the readers named in D4, `crates/agent-acp/src/stdio.rs`, `crates/agent/src/server.rs` and `crates/agent/benches/event_emit.rs`.

- No `cfg(feature)` path changes. No new dependencies. Provider plugins (wasm32-wasip1) do not contain this code. `querymt-agent-py` and `querymt-mobile-ffi` link the changed crates through `querymt-agent`; no source in them changes.

## Risks / Trade-offs

Shipped parts: the session key lookup runs inside the caller's `IMMEDIATE` transaction, so it adds no race (D5), and the log reader and `wal_watch` only read the `-wal` file. No risk of note remains.

The risks below belong to grouping (D2 to D4, Not built). They stay as the record for a later attempt and do not apply to what shipped. Task numbers 2.x to 5.x and the spec scenarios named in them refer to the dropped plan, which is described in tasks.md under "Not built".

- [Events lost on a crash] A non-awaited event produced less than 50 ms before the process dies is not journaled; today that gap is about a millisecond. → Awaited events (accounting ledger, plan updates) are not delayed. `reconcile_orphaned_run` already closes tool calls and runs that a dead process left open. Documented in `event-ordering.md`.
- [Message stored, its event not yet journaled] The gap between a history row and its journal event grows from about 1 ms to at most 50 ms. → No reader pairs the two tables without going through D4.
- [A reader that was missed in D4] It would show a session up to 50 ms stale. → Task 3.4 enumerates callers by method name and records each decision; the three spec scenarios test load, history and export.
- [Timing tests on a paused clock] The window scenarios assert behaviour at 49 ms and 50 ms. Storage calls run on blocking threads, and whether Tokio's paused clock advances on its own while such a call is in flight was not checked. → Task 2.1 checks it first. If the clock does advance, those tests advance time by hand on a current-thread runtime and never rely on auto-advance.
- [Slower tests] Tests that emit a non-awaited durable event and wait for it on the fanout take up to 50 ms longer on real time. → Tasks 2.7 and 3.5 compare package test times with the task 2.1 baseline and report any package that grows by more than 10%.
- [Prompt response up to 50 ms later] The response waits for the connection to reach `event_tip`; trailing non-awaited events wait for the window. → Accepted. The 30 s safety limit is unaffected.
- [Grouping gains less than estimated] Events may be followed by nudging deltas more often than assumed. → W1 is measured before the writer is changed, and the workflow follow-up in tasks.md measures a real session.
- [Slow tools split the group] The reference step assumes both tool calls finish within 50 ms. A call that runs longer lets the window end, so its start event commits before its end event and the step takes one more commit per such call. `shell` calls are usually slower than that. → Accepted: W1 is a best case for tool-heavy steps, and the real-session measurement shows the mix.
- [The reference step drifts from real turns] `reduce-agent-harness-overhead` group F removes events from real turns. → The step is defined in the spec, not derived from a recording, and contains none of the events that change removes.

## Migration Plan

1. Order of work is in proposal.md and is history: group 1 of this change, then group 7 of `reduce-agent-harness-overhead`, then a new measurement and the user's decision to stop (decision record).
2. Ships with the binary. No data migration and no configuration.
3. Rollback is a revert. A reverted binary reads journals written by the new one unchanged, because nothing about stored rows differs.
4. Mesh nodes need not upgrade together: the session key lookup is local to the node that writes the journal.

## Open Questions

- Whether `wal_watch` should later become a `qmt` subcommand. It does not affect this change.
