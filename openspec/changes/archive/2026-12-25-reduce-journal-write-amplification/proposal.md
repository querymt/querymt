# Proposal

## Why

A running agent writes far more to disk than it stores. Measured on a live `qmtcode` instance (read-only sampling of the write-ahead log, 70 s window, three sessions): 135 journal events caused 147 commits and 1156 log pages, which is 4.65 MB of log for about 40 KB of event payload, or 34.5 KiB per event. Since 2026-11-21 that database's log has restarted 9365 times, so at least 36 GiB of log were written to hold a few hundred MB of data. This is SSD wear with no benefit to the user.

The cause is commit granularity, not contention. The per-session writer batches only what is already queued when it wakes, and the turn loop awaits storage writes, tools and the provider between most emits, so events commit in small groups. Of the 147 commits above, 26 were messages and 23 were progress entries, which leaves at most 98 for the 135 events: about 1.4 events per commit. Each transaction rewrites the same bookkeeping and index pages. Over one log cycle about 1000 pages were written for about 200 distinct pages.

## What Changes

What shipped:

- **No rewrite of the session key on append.** Appending an event to a session that already has events no longer updates the row that maps the session to its journal key. Before, 64% of commits rewrote that index page for no change.
- **Write-volume measurement.** A test helper (`read_wal`, in the `test-support` feature of `querymt-agent-sqlite`) and a small example (`wal_watch`) read commits, pages and distinct pages from a database's write-ahead log, so write volume can be asserted in tests and watched on a real database. A reference model step is checked in as the test `reference_step_pages_grouped_vs_today`: it compares the page cost of today's writer with a grouped write of the same step, and is the evidence behind design D6.

What was planned and is not built: group commit for durable events (a 50 ms window in the session writer), the flush of pending events before client-facing journal reads, the bench rows for it, and the BREAKING ACP timing change that came with them. The stop-rule measurement passed (grouped writes 74.5% of today's pages for the reference step), but at the gate the user decided on 2026-12-23 to stop: the sample after this change and group 7 of `reduce-agent-harness-overhead` was 70 commits and 631 pages per minute, the best case left for grouping is about 160 pages (0.65 MB) per minute, and that does not justify the added delay, crash window and writer complexity. The record is in design.md, "Decision record: grouping not built"; the designs stay there, marked "Not built".

## Order of work

History, as it happened:

1. Group 1 of this change (measurement and session key lookup), merged as `402337a9`.
2. Group 7 of `reduce-agent-harness-overhead` (journal content), merged as `558b6450`.
3. A new measurement with `wal_watch` and the user's decision to stop (task 2.1).

## Non-goals

- **Event grouping.** Designed and not built (see What Changes). A later change can start from design D2 to D4 and D6.
- **Fewer journal events.** `reduce-agent-harness-overhead` (group F) removes `progress_recorded` for tool calls and model responses and stops journaling `snapshot_start` / `snapshot_end`. Those were 33% of the events measured above, and each progress entry was a second commit. This change does not repeat that work; the reference step used here contains none of the events it removes.
- **Cross-session batching.** `batch-journal-writes-across-sessions` stays a separate change. It measures latency under contention; this change gives it a bytes-written metric to use.
- **Committing messages and events together.** Message history is written by a separate storage call with its own transaction (about 8 pages each). Joining the two needs a storage redesign.
- **Throttling `sessions.updated_at`.** Each stored message rewrites the session row and two index pages. Throttling it changes `updatedAt` in `session/list` and needs its own review of readers.
- **Removing `AUTOINCREMENT`.** It rewrites one bookkeeping page per commit, but removing it allows `stream_seq` reuse after a rewind and needs a table rebuild on multi-GB databases.
- **Checkpoint interval.** Raising `wal_autocheckpoint` saves an estimated 3-5% of total writes. Left out until measured.
- **Worktree creation.** Creating a delegate worktree wrote about 3500 files (tens of MB) in one observed minute. That is the other large writer and is unrelated to SQLite.

## Capabilities

### New Capabilities

- `session-storage-write-volume`: what a journal append may modify: appending to a known session writes only the new event, plus any rows its content requires (shared content and its links, and the plan projection of a todo update).

### Modified Capabilities

None. The planned changes to `session-event-stream` (a bound on grouping delay, streamed output not waiting, journal reads reflecting pending events) belonged to grouping and are not part of this change.

## Impact

- **Packages**
  - `querymt-agent-sqlite` (features: `test-support` gains the write-ahead log reader): `insert_journal_event`, and a new example `wal_watch`.
  - `querymt-agent-services` (features: none): a test in `session_event_stream.rs`. The writer is unchanged.
- **Public Rust API**: additions only, behind `test-support`: the log reader (`read_wal`, `wal_path`, `WalStats`). No signature changes.
- **ACP**: none. No timing, payload, method or typeshare change, so no `querymt-gpui` follow-up is needed.
- **Session DB schema**: none. No migration.
- **Config, hooks, middleware, tools, Extism contract, Python bindings**: none.
- **Docs**: `docs/docs/agent/session-storage.md` ("Measuring write volume"), `CHANGELOG.md` "Unreleased".
- **Durability**: unchanged.
- **BREAKING**: none. The ACP timing change in the original plan is not built.
- **In-flight changes touching the same code**: `reduce-agent-harness-overhead` (event classification, not the writer), `batch-journal-writes-across-sessions` (replaces the per-session writer; it has no grouping rules to keep), `speed-up-session-history-reads` (journal read paths; no flush call is added).
