# QueryMT Agent - Session Storage

Sessions, their messages and their event journal live in one SQLite database. This page describes how large content is stored, what happens to an existing database on upgrade, how deleting a session works, and how to roll back.

## What is stored once

Text of 256 bytes or more inside a stored message part or journal event is kept once per database, however many parts, events and forks contain it. The part or event holds a short internal reference in place of the text; reading it returns exactly the text that was written. Each element of a stored tool list (`tool_baseline`, `tool_change` and `tools_available`) is kept once whatever its size, so loading a session again does not store its 30 tool definitions again.

- Two texts are the same only when they are byte-for-byte identical. Arguments the model wrote in indented form and the compact form the runtime journals are two texts.
- A fork stores its own messages and events, but their large texts are shared with the source. Deleting either session leaves the other readable.
- Content is removed in the same operation that removes its last part or event: rewind, replacement of a remote session's copy, and session deletion.
- Fields that SQL reads (`call_id`, `run_id`, `delegation_id`, `tool_name`, `finish_reason`, `provider`, `model` and everything in `accounting`) always stay inline.

## Upgrading an existing database

The first open of a database written by an earlier version does the following, in order:

1. **Migrations.** The event journal is re-keyed to an integer session reference and the content store, the session search index and the conversion state are created. This copies the journal once. The process that upgrades holds an exclusive lock on `<database>.upgrade-lock` (a file left next to the database) from its first step to its last, so two processes never run steps of one database at the same time; a second process opening the database meanwhile waits for up to five minutes for that lock and for the database's write lock, then finds the steps done. A database that is already current takes no lock.
2. **One-time `VACUUM`.** The database is switched to `auto_vacuum = INCREMENTAL`, which an existing database only adopts through a full `VACUUM`. The log records the file size before and after, and how long it took. The `VACUUM` needs free disk space of up to twice the size of the database (SQLite writes a temporary copy, then writes it back through the write-ahead log); if it fails (another process has the file open, or the disk is full) a warning is logged, the database stays usable at its previous size and the next open tries again. The five-minute wait of step 1 covers migrations only: this `VACUUM` runs with the normal five-second busy timeout, in every opening process that finds the file not yet switched.
3. **Background conversion.** Opening does not wait for it. A background task converts the rows written before the content store existed, at most 200 rows or 4 MiB per step (a step always takes its first row, so a single row larger than 4 MiB makes a step of its own) and 50 ms apart, first message parts, then events. Every session is fully readable and writable before, during and after conversion. Rows written after the upgrade are already stored in shared form. An interrupted conversion continues from its cursor the next time the database is opened, and no row is converted twice.
4. **Compacting `VACUUM`.** When conversion has finished, the task runs one more full `VACUUM`, once per database. Returning free pages does not merge the half-empty pages that shrunken rows leave behind, so without it the journal table keeps most of its old size; the `VACUUM` rebuilds every table and index compactly. The completion is recorded in `storage_maintenance` (`compacted_after_conversion`), so it does not run again, also not after a reopen. A database with nothing to convert (a new one) is marked done without running it. The log records the size before and after and the duration. Like the first one it needs free disk space of up to twice the size of the database, and it blocks the database's single connection while it runs: every read and write of the process waits for it (13 s measured on a 4.9 GiB database, 3.0 GiB afterwards, on a local SSD; longer on larger databases or slower disks). It also holds the database's write lock, so a write from another process that has the file open fails as busy after five seconds of waiting. If it fails (busy, disk full) a warning with the duration is logged, nothing is recorded, the database stays usable, and the task tries again after an hour or on the next open.
5. **Returning space.** When nothing is left to convert, the task returns free pages to the file system in steps of 2000 pages, and runs `PRAGMA optimize` at most once an hour. A delete or rewind wakes the task; otherwise it sleeps for up to ten minutes.

The write-ahead log is limited to 64 MiB once its content has been checkpointed (`journal_size_limit`).

The conversion shrinks the file only as far as the data allows: the saving is the content that was stored more than once (a tool result in its part and in its event, the same tool list in every session, forks). Run the `storage_report` example (`cargo run -p querymt-agent-sqlite --example storage_report -- <database>`) on a copy to see the figures; it opens the database read-only.

## Deleting a session

Deleting a session removes everything it owns in one transaction: its messages and parts, its journal events, the shared content that nothing else refers to, its history epoch, remote sync state and profile binding. Cost records (`llm_attempt_started`, `llm_attempt_settled` and `llm_request_end` events) are removed with the journal; this is the one deliberate exception to the accounting retention guarantee.

```mermaid
sequenceDiagram
    participant C as caller
    participant R as delete_session
    participant DB as SQLite

    C->>R: delete_session(public_id)
    R->>DB: BEGIN IMMEDIATE
    R->>DB: DELETE FROM sessions WHERE public_id = ?
    DB-->>DB: cascade: messages, message_parts, message_part_blobs, tasks, plans, revert_states
    DB-->>DB: trigger: remove content with no remaining link
    R->>DB: DELETE FROM journal_sessions WHERE public_id = ?
    DB-->>DB: cascade: event_journal, event_blobs
    DB-->>DB: trigger: remove content with no remaining link
    R->>DB: DELETE history epoch, remote sync, coverage, epoch, profile binding
    R->>DB: COMMIT
    R-->>C: Ok, or SessionNotFound if no sessions row
```

Dismissing a remote session removes this node's copy of it as well (its journal and sync state, unless a local session has the same id). The owner node's data is not touched; attaching again transfers the history from the owner again.

Deleting a session and creating another with the same id resets its history epoch to 0.

## Measuring write volume

`wal_watch` shows how much a running agent writes to the session database. It reads only the `-wal` file, read-only, and never opens the database, so it is safe to run against a database that is in use:

```bash
cargo run -p querymt-agent-sqlite --example wal_watch --features test-support \
    -- <path/to/sessions.db> --secs 60
```

`--secs` is the length of the window (default 60). It prints one line:

```text
wal_watch: 3.0 s, 20 commits, 20 pages, 80.5 KiB, 1.0 pages/commit, 0 log restarts
```

- **commits**: transactions committed to the log in the window. A stored message is one transaction; the per-session event writer puts the journal events that are queued together (up to 64) into one, so this counts transactions, not events.
- **pages**: database pages written to the log in the window. A commit rewrites every page it changes, so a small write still costs several pages.
- **KiB**: the bytes those frames take in the log file (page size plus the 24-byte frame header). This is log traffic, not a measurement of what reaches the disk.
- **pages/commit**: pages divided by commits, or `n/a` without commits. Lower is better.
- **log restarts**: how many times the log was started over in the window (after a checkpoint has moved its content into the database). The log is polled every 100 ms; frames that a restart discards between two polls are not seen, so the figures are a lower bound when this is not 0.

Only writes made after the command starts are counted.

## Rolling back

There is no down migration, and an older build cannot open an upgraded database. To go back, stop every process that uses the database and restore a copy of the database file (and its `-wal` and `-shm` files, if present) taken before the upgrade. Take that copy before the first open of the new version: the first open runs the migrations and the `VACUUM`.
