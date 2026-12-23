# Proposal

## Why

A running agent writes far more to disk than it stores. Measured on a live `qmtcode` instance (read-only sampling of the write-ahead log, 70 s window, three sessions): 135 journal events caused 147 commits and 1156 log pages, which is 4.65 MB of log for about 40 KB of event payload, or 34.5 KiB per event. Since 2026-11-21 that database's log has restarted 9365 times, so at least 36 GiB of log were written to hold a few hundred MB of data. This is SSD wear with no benefit to the user.

The cause is commit granularity, not contention. The per-session writer batches only what is already queued when it wakes, and the turn loop awaits storage writes, tools and the provider between most emits, so events commit in small groups. Of the 147 commits above, 26 were messages and 23 were progress entries, which leaves at most 98 for the 135 events: about 1.4 events per commit. Each transaction rewrites the same bookkeeping and index pages. Over one log cycle about 1000 pages were written for about 200 distinct pages.

## What Changes

- **Group commit for durable events.** A session's writer waits up to 50 ms for more events before it commits, so events produced close together share one transaction. The wait ends at once when a producer awaits the event (accounting records, plan updates), when the stream is flushed, when 64 events are waiting, or when streamed model output is waiting behind the pending event. **BREAKING** (ACP timing only): a durable session update that nothing follows reaches clients up to 50 ms later than today. Order, payloads and methods are unchanged.
- **Reads see pending events.** A read of a live local session's journal on behalf of a client (load, history, preview, export) first waits for that session's pending events, so the wait is never visible as a missing event.
- **No rewrite of the session key on append.** Appending an event to a session that already has events no longer updates the row that maps the session to its journal key. Today 64% of commits rewrite that index page for no change.
- **Write-volume measurement.** A test helper and a small example read commits, pages and distinct pages from a database's write-ahead log, so write volume can be asserted in tests and watched on a real database. A reference model step is checked in as a regression test.
- **Stop rule.** The measurement is built first. If grouping does not cut the reference step's log pages to 80% or less of what today's writer writes for it, grouping is not built and the result is recorded.

Expected effect, as an estimate to be confirmed by the first task group: the reference model step goes from about 9 commits to 6 and writes 65% to 77% of the log pages it writes today. The upper end is close to the stop rule's 80% limit, so the measurement decides whether grouping is built.

## Order of work

1. **Group 1 of this change** (measurement and session key lookup). It changes no behaviour and gives a before/after figure for the next step.
2. **Group 7 of `reduce-agent-harness-overhead`** (journal content). It removes about a third of the journal events and one progress-entry commit per tool call and per model response, with no added delay and no crash window. On the measured window that is 23 of 147 commits for certain and up to 45 more, depending on how many of the removed events had a commit of their own. Log pages were not measured.
3. **Measure again** with `wal_watch`. Groups 2 to 5 of this change start only after that, when the user confirms that the remaining volume is worth the 50 ms delay and the crash window.

## Non-goals

- **Fewer journal events.** `reduce-agent-harness-overhead` (group F, not yet implemented) already removes `progress_recorded` for tool calls and model responses and stops journaling `snapshot_start` / `snapshot_end`. Those are 33% of today's events, and each progress entry is a second commit. This change does not repeat that work. It is done before the grouping in this change (see "Order of work"); the reference step used here contains none of the events it removes.
- **Cross-session batching.** `batch-journal-writes-across-sessions` stays a separate change. It measures latency under contention; this change gives it a bytes-written metric to use.
- **Committing messages and events together.** Message history is written by a separate storage call with its own transaction (about 8 pages each). Joining the two needs a storage redesign.
- **Throttling `sessions.updated_at`.** Each stored message rewrites the session row and two index pages (about 10% of pages after this change). Throttling it changes `updatedAt` in `session/list` and needs its own review of readers.
- **Removing `AUTOINCREMENT`.** It rewrites one bookkeeping page per commit, but removing it allows `stream_seq` reuse after a rewind and needs a table rebuild on multi-GB databases. Grouping amortises the cost instead.
- **Checkpoint interval.** Raising `wal_autocheckpoint` saves an estimated 3-5% of total writes. Left out until measured.
- **Worktree creation.** Creating a delegate worktree wrote about 3500 files (tens of MB) in one observed minute. That is the other large writer and is unrelated to SQLite.
- **A configuration key for the window.** The window is a constant.

## Capabilities

### New Capabilities

- `session-storage-write-volume`: how much the session store writes to disk for a given amount of session activity: which events share a commit, what an append may modify, and the bound for a reference model step.

### Modified Capabilities

- `session-event-stream`: adds a bound on how long grouping may delay a durable event, the guarantee that streamed model output does not wait for the grouping window, and the guarantee that a journal read reflects events produced before it.

## Impact

- **Packages**
  - `querymt-agent-services` (features: none; `test-support` gains nothing): the per-session writer in `session_event_stream.rs`, and a flush-before-read helper on `EventSink`.
  - `querymt-agent-sqlite` (features: `test-support` gains the write-ahead log reader): `insert_journal_event`, and a new example `wal_watch`.
  - `querymt-agent-kernel`, `querymt-agent-acp` (features: none): journal reads for clients call the flush helper.
  - `querymt-agent` (features: none changed): `benches/event_emit.rs` gains the grouped writer in its `production` rows and a window parameter.
- **Public Rust API**: additions only. `querymt-agent-sqlite` `test-support` exports the log reader; `EventSink` gains one method. No signature changes.
- **ACP**: timing of durable `session/update` notifications as described above. No payload, method or typeshare change, so no `querymt-gpui` UI follow-up is needed.
- **Session DB schema**: none. No migration.
- **Config, hooks, middleware, tools, Extism contract, Python bindings**: none.
- **Docs**: `docs/docs/agent/event-ordering.md`, `docs/docs/agent/session-storage.md`, `CHANGELOG.md` "Unreleased".
- **Durability**: a non-awaited event can be lost if the process dies within 50 ms of producing it. Awaited events (the accounting ledger) are unaffected.
- **In-flight changes touching the same code**: `reduce-agent-harness-overhead` (event classification, not the writer), `batch-journal-writes-across-sessions` (would replace the per-session writer; it must keep the grouping rules of this change), `speed-up-session-history-reads` (journal read paths that gain the flush call).
