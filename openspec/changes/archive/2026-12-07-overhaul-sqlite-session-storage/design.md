# Design

## Context

See proposal.md for motivation. This section records only what shapes the approach.

Current state, all in `crates/agent-sqlite`:

- One connection behind `Arc<Mutex<Connection>>` (`src/session/sqlite_storage/mod.rs` `SqliteStorage`), every call through `blocking::with_conn`. WAL with `synchronous=NORMAL`, foreign keys on, rusqlite's default 5 s busy timeout. Bundled SQLite is 3.54.1 (`libsqlite3-sys` 0.40).
- `migrations.rs` `apply_migrations` runs each `Migration.apply` and then inserts into `schema_migrations` as a separate statement. `MIGRATIONS` ends at `0042_workspace_result_publisher`. Fresh databases run `schema.rs` `init_schema` (through `0001_initial_reset`) and then every later migration, so later migrations must be no-ops on a fresh schema. `legacy_baseline_upgrade_matches_fresh_install` (tests.rs) compares the two.
- `event_journal` has `event_id TEXT PRIMARY KEY`, `stream_seq INTEGER UNIQUE`, `session_id TEXT` (the 36-character public id, no foreign key), and a counter table `event_journal_seq`. `event_journal.rs` `insert_journal_event` allocates from the counter with an `UPDATE ... RETURNING` per event.
- Relayed events of remote sessions live in the same table under a session id that has no `sessions` row, so the journal cannot reference `sessions(id)`.
- `message_parts.content_json` and `event_journal.payload_json` hold serde JSON. `serde_json` has `preserve_order` and `float_roundtrip` enabled workspace-wide, so a round trip through `serde_json::Value` changes neither key order nor numbers.
- `session_store.rs` `fork_session_with_context` copies every message, part and prompt/assistant event of the source up to the fork point.
- `repo_session.rs` `SqliteSessionRepository::delete_session` deletes only the `sessions` row. `event_journal`, `event_journal_history_epoch`, `remote_session_sync`, `remote_session_coverage`, `remote_session_epoch` and `profile_bindings` are keyed by the text id and stay.
- `sessions_fts` is contentless (`content=''`); its triggers issue `'delete'` without the old column values, which removes nothing.
- Tool definitions are recorded in three places: `MessagePart::ToolBaseline.tools`, `MessagePart::ToolChange.added` (`crates/agent-core/src/model.rs`) and the durable `AgentEventKind::ToolsAvailable.tools` event. The event is emitted when the offered set differs from `SessionRuntime.last_offered_tools`, which is in-memory state and starts empty (`crates/agent-runtime/src/agent/execution/transitions.rs`, near `last_offered_tools.lock().replace`). So the full tool list is journaled again at the first turn after each load of a session.
- Where the same content is written twice, the two copies are not always the same text (read from `crates/agent-runtime/src/agent/execution/tool_calls.rs` `execute_prepared_inner` and `prepare_tool_call_inner`):
  - `ToolCallStart.arguments` and `ToolResult.tool_arguments` are one string, `serde_json::to_string` of the parsed arguments, also after a pre-tool-use hook replaced the input.
  - The arguments in the assistant message are the model's own text. They equal the other two only when the model wrote compact JSON in the same form and no hook or repair changed the input.
  - `ToolCallEnd.result` is every text block of the final result joined with newlines, built after post-tool-use hooks and truncation. It equals the stored `ToolResult.content` text only when the result is a single text block.
- `reduce-agent-harness-overhead` (in progress; its group 7 is open) stops writing a `progress_entries` row and a `progress_recorded` event per tool call and per model response, both of which hold the tool arguments again, and stops journaling `snapshot_start` and `snapshot_end`. Its proposal reports 46.8k `progress_recorded` events, 28 MB and 18% of journal rows, in 14 days of the user's sessions. Existing journals keep those rows.

Constraints:

- Migrations are forward-only and released ones are not edited (openspec/config.yaml). The user approved one exception for this change: `migration_0026_pending_fork_isolation` (D2).
- `session-prompt-records` requires forks to hold their own messages and events, a 64 MiB page cache, and specific message indexes. `llm-cost-accounting` excludes full session deletion from its retention guarantee, so removing cost events on delete conflicts with no existing requirement.
- The stored JSON shape of parts and events is read by SQL in several places (`json_extract` of `$.data.run_id`, `$.data.delegation_id`, `$.data.tool_name`, `$.data.finish_reason`, `$.data.accounting`, `$.data.call_id`, and `$.data.provider` and `$.data.model` in `get_recent_models_view`). Those fields are short and must stay inline.

Verified while planning, against in-memory SQLite with the proposed DDL: cascade deletes fire the link-table triggers and remove content exactly when its last reference goes; `AUTOINCREMENT` does not reuse numbers; a `contentless_delete=1` FTS5 table drops old tokens on `INSERT OR REPLACE` and `DELETE`; the range read plans as `MERGE (UNION ALL)` over two partial indexes with no temporary sort; partial indexes on one `kind` are used only when the kind is a literal in the SQL text.

## Goals / Non-Goals

**Goals:**

- Fix the listed defects without changing ACP payloads, typeshare types or the decoded shape of parts and events.
- Store each large text and each tool definition once, with a design in which an inline row and a shared row are both always valid, so conversion can be lazy and partial.
- Make "delete a session" one transaction that removes everything, driven by foreign keys where the schema allows it.
- Keep every upgrade step safe to interrupt and safe to race.

**Non-Goals:**

- Design-level additions to the proposal's non-goals: no change to how `kind` and `origin` are stored, no interning of `source_node_id`, and no new public maintenance API beyond the step function described in D7.

## Decisions

### D1. Measure first; the result sets the sharing threshold

Add `crates/agent-sqlite/examples/storage_report.rs`. It opens a database read-only (`connect_with_options(path, false)`), writes nothing, and prints:

- bytes per table and per index from `dbstat`;
- bytes by event `kind` and by `part_type`;
- the net saving of sharing strings at thresholds of 128, 256, 512 and 1024 bytes, computed by hashing every string of stored parts and events in memory and applying the overhead formula of D4;
- the saving of sharing tool definitions across `tool_baseline` and `tool_change` parts and `tools_available` events;
- bytes held by rows that this change does not deduplicate, so their size is known: the `tasks`, `delegations`, `intent_snapshots`, `decisions`, `artifacts` and `progress_entries` tables, and the events that carry the same structs.

The storage work does not depend on the result. The result has one use: `SHARE_MIN_BYTES` (D4) is set to whichever of 256, 512 and 1024 has the largest net saving on the user's database, and stays 1024 if the report cannot be run there. The specs hold for any of the three values. The report was run on the user's database and chose 256 (D4, task 1.4).

Alternative: a stop rule that drops the content store when the projected saving is under 20% (this design before its revision). Removed at the user's request: removing the duplicates is a goal of the change, not an optimisation to be justified.

### D2. Migration runner: transactional steps, long wait while upgrading

`Migration` gains a second form: `apply: MigrationFn`, where `MigrationFn` is `Legacy(fn(&mut Connection))` for `0001`–`0042` and `Atomic(fn(&Transaction))` for new ones. For an `Atomic` step the runner skips a step already recorded without taking a lock; otherwise it opens `BEGIN IMMEDIATE`, re-reads `schema_migrations` for that version inside the transaction, skips if present, otherwise applies it and inserts the record, then commits. Two processes therefore serialize on SQLite's write lock and the loser sees the step as done.

While `apply_migrations` runs, the connection's busy timeout is raised to 300 s and restored to 5 s afterwards, so a second process waits for a long step instead of failing with `SQLITE_BUSY`.

Legacy steps keep their functions untouched, with one exception. They manage their own transactions and some change connection pragmas (`foreign_keys`), so SQLite's write lock cannot span one from its check to its record. When any step is pending, the runner therefore holds an exclusive OS file lock on `<database>.upgrade-lock` (`std::fs::File::try_lock`, polled for up to the same 300 s) from its first check to its last record; a database with every step recorded takes no lock, and in-memory databases take none. The lock file is left in place: removing it would let a waiter lock an unlinked file while a newcomer locks a new one. The runner still re-reads the applied set before each legacy step, so the process that waited finds the steps done.

The exception: `migration_0026_pending_fork_isolation` is a bare `CREATE TABLE`, so a database that crashed between that step and its record fails to open. It becomes `CREATE TABLE IF NOT EXISTS session_fork_isolation_intents (...)` with the same columns. The resulting schema is identical, so `legacy_baseline_upgrade_matches_fresh_install` is unaffected. The user approved this edit of a released migration for this change only.

A new test re-runs every legacy step: for each of `0002`–`0042` it migrates the baseline fixture up to and including that step, deletes the step's `schema_migrations` record, and opens the database again. `0026` is the only step the review found that cannot be re-run. If the test finds another, that step is reported to the user and is not edited under this approval. The test found no other (task 2.3).

Alternatives: a lock file next to the database (new mechanism, does not help crashes); `PRAGMA user_version` or `rusqlite_migration` (would have to coexist with 42 recorded string versions).

### D3. Event journal re-key

New shape, created by migration `0044` for existing and fresh databases alike. `init_schema` keeps the old journal table, because legacy steps `0015`, `0024` and `0032` run after it on a fresh database and index `event_journal(session_id, ...)`; `0044` converts the (empty) table there exactly as on an old database (DEV-3):

```sql
CREATE TABLE journal_sessions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    public_id TEXT NOT NULL UNIQUE
);
CREATE TABLE event_journal (
    stream_seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_ref INTEGER NOT NULL REFERENCES journal_sessions(id) ON DELETE CASCADE,
    session_seq INTEGER,
    timestamp INTEGER NOT NULL,
    origin TEXT NOT NULL DEFAULT 'local',
    source_node TEXT,
    source_node_id TEXT,
    source_seq INTEGER,
    kind TEXT NOT NULL,
    event_id BLOB NOT NULL,
    payload_json TEXT NOT NULL
);
```

Indexes:

| Index | Columns and predicate | Serves |
|---|---|---|
| `idx_event_journal_session_seq` | `(session_ref, stream_seq)` | session stream reads, range deletes |
| `idx_event_journal_session_order` (unique) | `(session_ref, session_seq) WHERE session_seq IS NOT NULL AND source_node_id IS NULL` | local numbering constraint, `max_session_seq`, range read |
| `idx_event_journal_relayed_order` (new) | `(session_ref, session_seq) WHERE session_seq IS NOT NULL AND source_node_id IS NOT NULL` | range read of relayed rows |
| `idx_event_journal_source_identity` (unique) | `(session_ref, source_node_id, source_seq) WHERE source_node_id IS NOT NULL AND source_seq IS NOT NULL` | replay de-duplication, remote paging, `latest_source_seq` |
| `idx_event_journal_run_lifecycle` | `(session_ref, stream_seq) WHERE kind IN ('run_started', 'run_completed')` | `last_unfinished_run` |
| `idx_event_journal_request_end` (new) | `(session_ref, stream_seq) WHERE kind = 'llm_request_end'` | `get_session_list_meta_stats` |
| `idx_event_journal_provider_changed` (new) | `(session_ref, stream_seq) WHERE kind = 'provider_changed'` | `get_recent_models_view` |

Removed: the `event_id` primary-key index, the `stream_seq` unique index, `idx_event_journal_timestamp`, `idx_event_journal_origin` (no query in the crate can use either), the `created_at` column (duplicates `timestamp`, never read) and `event_journal_seq`.

Details:

- `stream_seq` becomes the rowid. `AUTOINCREMENT` gives the never-reuse guarantee the counter table gave. The migration copies rows with their existing `stream_seq`, then sets `sqlite_sequence.seq` for `event_journal` to `max(seq, event_journal_seq.next_seq - 1)` so numbers of deleted events are not reissued.
- `event_id` stays on `DurableEvent` as a hyphenated string. It is stored as the 16-byte UUID through rusqlite's `uuid` feature (already enabled). Nothing looks events up by it, so it carries no index.
- `journal_sessions` exists because relayed sessions have no `sessions` row. `insert_journal_event` resolves the id with `INSERT INTO journal_sessions(public_id) VALUES (?1) ON CONFLICT(public_id) DO UPDATE SET public_id = excluded.public_id RETURNING id`, using `prepare_cached`. Reads resolve with a scalar subquery on the unique index.
- `load_session_range` becomes two branches joined by `UNION ALL ... ORDER BY session_seq`, one per partial order index. `latest_source_seq` adds `AND source_seq IS NOT NULL`.
- Queries that filter on one kind write the kind as a SQL literal, taken from the `AgentEventKind::*_TAG` constants with `format!`, because a bound parameter prevents use of the partial index. The same rule and its reason are already documented on `migration_0032_event_journal_run_lifecycle_index`.
- The sidecar tables (`event_journal_history_epoch`, `remote_session_sync`, `remote_session_coverage`, `remote_session_epoch`) keep their text keys. They are small, and re-keying them would touch every remote sync query for no measurable saving. D5 deletes from them explicitly.

Alternative: keep the text key and only drop the unused indexes. Rejected because the 36-byte id repeated in the row and in four indexes is the largest fixed per-event cost, and because the integer key is what lets a foreign key remove a session's journal.

### D4. Content store: strings stored once, referenced from JSON

New module `src/session/sqlite_storage/content_store.rs` and tables:

```sql
CREATE TABLE content_blobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    hash BLOB NOT NULL UNIQUE,          -- SHA-256 of the UTF-8 bytes
    content TEXT NOT NULL
);
CREATE TABLE message_part_blobs (
    part_id INTEGER NOT NULL REFERENCES message_parts(id) ON DELETE CASCADE,
    blob_id INTEGER NOT NULL REFERENCES content_blobs(id),
    PRIMARY KEY (part_id, blob_id)
) WITHOUT ROWID;
CREATE INDEX idx_message_part_blobs_blob ON message_part_blobs(blob_id);
CREATE TABLE event_blobs (
    stream_seq INTEGER NOT NULL REFERENCES event_journal(stream_seq) ON DELETE CASCADE,
    blob_id INTEGER NOT NULL REFERENCES content_blobs(id),
    PRIMARY KEY (stream_seq, blob_id)
) WITHOUT ROWID;
CREATE INDEX idx_event_blobs_blob ON event_blobs(blob_id);
```

Two `AFTER DELETE` triggers, one per link table, delete the `content_blobs` row when no link in either table still names it. Because the links cascade from parts and events, every delete path (rewind, `reset_remote_source`, session delete, future ones) cleans up without code.

Write path (`intern`), run inside the same write transaction as the row:

1. Serialize the part or event as today. If the text is shorter than `SHARE_MIN_BYTES`, does not contain `"\u001e`, and is not a `tool_baseline` part, a `tool_change` part or a `tools_available` event, store it unchanged. Most events take this path and pay nothing.
2. Otherwise parse to `serde_json::Value` and walk it. Each string of `SHARE_MIN_BYTES` or more is replaced by the reference string `U+001E` + `qmt-blob:` + decimal id. A string that itself starts with `U+001E` gets one more `U+001E` prepended, so no stored text can be mistaken for a reference.
   The fields that SQL compares are never replaced, whatever their length, so a long value cannot hide from a `json_extract`: `$.data.call_id`, `$.data.run_id`, `$.data.delegation_id`, `$.data.tool_name`, `$.data.finish_reason`, `$.data.provider`, `$.data.model`, and every string inside `$.data.accounting`. They always stay inline, unescaped.
3. Tool definitions are shared one element at a time, whatever their size: each element of `$.data.tools` in a `tool_baseline` part and in a `tools_available` event, and each element of `$.data.added` in a `tool_change` part, is serialized compactly and replaced by `U+001E` + `qmt-json:` + id. All three hold `querymt::chat::Tool` values serialized by the same code, so equal definitions give equal text and one entry. A repeated `tools_available` event then costs its references and link rows, about 50 bytes per tool by the estimate below, in place of the definitions.
4. Blob ids come from `SELECT id FROM content_blobs WHERE hash = ?1`, and only on a miss from `INSERT INTO content_blobs(hash, content) VALUES (?1, ?2) ON CONFLICT(hash) DO UPDATE SET hash = excluded.hash RETURNING id` (the upsert covers a row another connection inserted after the read). The upsert alone rewrote the existing row and logged a page on every hit, which is the common case for content that is shared because it repeats (DEV-10). One link row is written per distinct blob per part or event.

Rows written before the content store and not yet converted hold plain text, in which a string may start with `U+001E` without having been escaped. They are exactly the rows with `parts_done < id <= parts_target` (events: `events_done < stream_seq <= events_target`), because every later row takes an id above the target and conversion advances the cursor in the transaction that rewrites the row. Readers load these bounds (`content_store::PlainRows`) and pass each row's flag to `resolve`, which returns a plain row as stored; `verify` skips plain rows. A fork copies a plain part by interning its text into the new row (the copy's id is above the target). It resolves, rewrites (`inherited`, `workspace_root`) and interns again every `turn_snapshot_start` and `turn_snapshot_patch` part, and copies every other part as its stored text and link rows. Copied events are resolved, re-pointed at the fork's messages and interned again; an event whose shared content is missing fails the fork with an error naming the event.

Read path (`decode_rows`, used for parts and events alike): if the row is plain or the stored text does not contain `\u001e`, deserialize it directly as today. Otherwise the reference ids are found by scanning the text for `"\u001e` followed by `qmt-blob:` or `qmt-json:`, fetched in one `SELECT ... WHERE id IN (SELECT value FROM json_each(?1))` per batch of rows, and the row is deserialized once, straight into its type (`content_store/decode.rs`): a deserializer wrapper follows the positions `walk` visits (`$.data` of the record, not its protected members, the tool list element by element, every string value below the other members) and hands the target the blob content in place of a `qmt-blob` reference, the parsed definition in place of a `qmt-json` reference, and an escaped string without its leading `U+001E`. The last reference to a blob in the batch takes its content instead of a copy. The reference path (parse to `Value`, substitute, `from_value`) stays the definition of a stored row: a row takes it when its text does not start with its type tag, when its decoding fails (so errors are the reference path's), or when the decoder handled fewer or more strings starting with `U+001E` than the text holds, which happens when such a string is in a position the decoder passes through (a protected member, a field the target ignores, a map key). `resolve_many` returns the substituted text instead, for the fork, which copies text.

A reference whose blob is missing is a serialization error naming the row; it is never replaced by empty text. A read selects its rows and fetches their blobs in one read snapshot (a savepoint), so a concurrent delete by another connection cannot remove a blob between the two. Journal reads resolve and decode their rows in batches of 256, one blob query per batch. `preview_tail` counts each linked blob in its budget at its size as a JSON string (`json_quote`), escapes included.

Why references are strings: a field keeps its JSON type, so `json_extract` on the short fields listed under Context keeps working, and `json_set` (used by D8 for `compacted_at`) preserves references untouched.

`SHARE_MIN_BYTES` is one constant in `content_store.rs`, 256: task 1.4 chose it from the report on the user's database (5033 MiB), where the net saving was 1088.62 MiB at 256 bytes, 1059.46 MiB at 512 and 1012.70 MiB at 1024 (1082.55 MiB at 128, not eligible). The threshold exists because sharing has a cost. Estimated from the row shapes above, not measured: a shared entry costs about 77 bytes (row plus the unique hash index), and each reference about 48 bytes (two link-index entries plus the reference string). A text of `L` bytes held by `N` rows therefore saves `(N - 1) * L - 77 - 48 * N` bytes: sharing two copies pays above roughly 175 bytes, and a text that occurs only once costs about 125 bytes more than storing it inline. `storage_report` applies this formula to real data.

Projection events (`intent_updated`, `task_created`, `task_updated`, `task_status_changed`, `decision_recorded`, `alternative_recorded`, `progress_recorded`, `artifact_recorded`, `delegation_requested`) share from `SHARE_ALWAYS_BYTES` = 1024, the bound of the requirement "Large content is stored once". Their text is held again by its own projection table, which is not shared, and below that bound it can also repeat across events of one projection: `task_created`, `task_updated` and `task_status_changed` each embed the whole task, so unchanged text such as `acceptance_criteria` is stored inline once per event. The threshold is kept because the measured trade-off favours it: sharing costs about 125 bytes per string plus a blob lookup on every read of the event, and resolving the strings of projection events was part of the measured journal-read slowdown (DEV-10), while each such repeat stays under 1024 bytes.

What string and element sharing does not catch, by construction:

- Arguments the model wrote in another form than the compact one (see Context). Both texts are kept.
- A tool result of several blocks: the event holds the blocks joined, the part holds them apart, so nothing is equal.
- Text below `SHARE_MIN_BYTES`, which stays inline in every row that holds it.
- Tasks, intents, decisions, artifacts, delegations and progress entries, whose table rows are not parts or events. Their copies inside events are shared with each other, not with the table row.

Conversion (D7) applies the same rules to existing rows, so stored `tools_available` events and the arguments inside old `progress_recorded` events are shared too.

Invariant: code never changes which blobs a stored row references in place; it writes a new row or deletes the row. `content_store::verify` (test and report use) checks that every reference has a link row, every link row has a reference, and no blob is unlinked.

`recompute_todo_plan` (`todo_plan.rs`) reads `$.data.arguments` of `todowrite` calls in SQL; it resolves a reference in Rust before parsing the arguments.

Alternatives:

- Drop content from journal payloads and rebuild it from message parts on read. Rejected: the journal is the unit of remote transfer, relayed sessions have no message parts, and rewind deletes parts and events separately.
- Read a fork's history through its parent chain. Rejected: conflicts with `session-prompt-records` / "Forked sessions reference their own messages", and compaction marks would leak between parent and child.
- Reference counts instead of link tables. Rejected: counters drift when one path forgets to decrement, and a cascade cannot decrement them without a JSON-parsing trigger on every deleted row.
- Whole-row sharing. Rejected: a part and its event have different envelopes, so it would share forks but not the part/event duplication.
- zstd compression. Not chosen now: it shrinks text but does not remove duplicates, and it adds a dependency. It can be layered on `content_blobs.content` later without another format change.

New dependency: `sha2 = "0.11"`, crate-local in `querymt-agent-sqlite`, default features. It is already in the lock file through `querymt-agent-core`. Provider crates do not depend on `querymt-agent-sqlite`, so wasm32-wasip1 builds are unaffected.

### D5. Session delete is one transaction

`SqliteSessionRepository::delete_session` runs, in one `BEGIN IMMEDIATE`:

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

`SessionNotFound` is decided by the first statement, before anything else is removed. The remote bookmark stays the caller's responsibility (`crates/agent-runtime/src/api/sessions.rs` `delete`, through `session::local_copy::remove_stored_copy`).

Removing a remote session bookmark removes that session's local copy. `remove_remote_session_bookmark` (`session_store.rs`) runs in one `BEGIN IMMEDIATE`: it deletes the bookmark and then, only if no `sessions` row has that id, deletes the `journal_sessions` row (cascading to `event_journal` and `event_blobs`) and the id's rows in `event_journal_history_epoch`, `remote_session_sync`, `remote_session_coverage`, `remote_session_epoch` and `profile_bindings`. The `sessions` check keeps a local session's journal when a bookmark with the same id is removed, which `delete` in `crates/agent-runtime/src/api/sessions.rs` does after deleting the session. It returns what it did to the copy (`RemoteCopyRemoval`: local session kept, removed, nothing stored). Both callers (`delete` there and `dismiss_remote_session` in `crates/agent-runtime/src/control/remote.rs`) run it through `remove_stored_copy`, one spawned task that holds the session's remote-sync lock through the transaction's outcome and the cache update, so a caller that stops waiting cannot release the lock early or skip the update; the dismissal drops the cached sync state unless that outcome kept a local session. `delete` then deletes the session; when no local row exists but the bookmark transaction removed a stored copy, the delete succeeds, and every path that removed a copy drops its cached state. After a permanent delete the session's ordered-stream position is reset too (`EventSink::forget_deleted_session`), so a later session with the same id numbers its events from 1; unloading a session keeps it. The owner node's data is not touched.

This makes one existing scenario unreachable by its stated route: `session-run-lifecycle` / "Mirrored remote run after the bookmark is removed" starts from a dismissed session whose journal still holds a mirrored run start. Its requirement still holds for databases that already contain such rows, and its test (`mirrored_remote_runs_are_not_reconciled_without_a_bookmark` in `crates/agent-runtime/src/session/run_reconcile.rs`) writes relayed events without a bookmark directly, so it keeps passing unchanged. Rewording that scenario needs a delta for `session-run-lifecycle`, which this change does not include; it is left to a later change.

After either commit the maintenance task (D7) is notified so freed pages are returned.

### D6. Session search index

Migration `0046` drops `sessions_fts` and its three triggers and recreates the table with `content='', contentless_delete=1` and the same columns and tokenizer, then repopulates it from `sessions` and each session's first intent summary.

Triggers: `sessions_ai` as today; `sessions_au` becomes `AFTER UPDATE OF public_id, name, cwd` and uses `INSERT OR REPLACE`; `sessions_ad` uses `DELETE FROM sessions_fts WHERE rowid = old.id`. `insert_intent_snapshot` (`session_store.rs`) uses `INSERT OR REPLACE` for the title. The `updated_at` bump in `add_message` no longer touches the index.

`search_sessions_with_lifecycle` (`view_store.rs`) propagates the count query's error instead of returning an empty page.

Alternative: external-content FTS with old values passed in the triggers. Rejected because the title column is derived from another table, so there is no single content table to point at.

### D7. Conversion and space reclaim: one maintenance step

Table `storage_maintenance(key TEXT PRIMARY KEY, value INTEGER NOT NULL)` holds `parts_target`, `parts_done`, `events_target`, `events_done`. Migration `0045` sets the targets to the highest `message_parts.id` and `stream_seq` at upgrade time; rows written afterwards are already shared.

`SqliteStorage::maintenance_step()` does one bounded unit in one transaction and reports `Pending` or `Idle`:

1. If parts remain: take up to 200 rows or 4 MiB of `content_json` with `parts_done < id <= parts_target`, intern each, update the row and its links, advance `parts_done`. Rows above the target were written by `intern` and are never selected.
2. Else if events remain: the same for `event_journal`, with `events_done < stream_seq <= events_target`.
3. Else, once per database: one full `VACUUM` that compacts the converted database (below).
4. Else: `PRAGMA incremental_vacuum(2000)` if the free list is not empty, and `PRAGMA optimize=0x10012` at most once an hour. The first run happens on an eligible maintenance step no earlier than one hour after the storage opened: the timer is checked only at the end of `maintenance::step`, so pending conversion work (branches 1-2) defers the check, and when maintenance is idle the check waits for the next wake (a delete or rewind, or the ten-minute sleep). Run at open, it recorded the statistics of a new, nearly empty database (`sessions` of one row), and SQLite then planned the session list with a scan of `sessions` per listed session until the next run; `0x10000` checks every table, not only those the connection queried, so a table that grew tenfold is analyzed again, and `0x10` keeps SQLite's default analysis row limit, so a run stays short while it holds the storage connection (DEV-11).

A row must never be interned twice: `intern` takes plain text, and applied to stored form it would escape the references and escaped strings again. The cursor makes each row visited once, and the update of a row and the advance of `parts_done` / `events_done` past it happen in one transaction, so readers (which use the same bounds, D4) never see a converted row flagged plain or the reverse.

`SqliteStorage::connect` spawns one background task for file databases opened with `migrate = true`. It holds a `Weak` to the connection, calls `maintenance_step` with a 50 ms pause while `Pending`, and otherwise sleeps until notified by a delete or rewind, or for ten minutes (one minute after a failed step). It ends when the storage is dropped. In-memory databases and `migrate = false` get no task; tests call `run_maintenance_to_completion()`.

Space reclaim needs `auto_vacuum = INCREMENTAL`, which an existing database only adopts through a full `VACUUM`. After migrations, if `PRAGMA auto_vacuum` is not `2`, `connect` sets it and runs `VACUUM` once, logging the file size before and after. If `VACUUM` fails (another process has the file open, or the disk is full) a warning is logged and the next open tries again. `init_schema` sets the pragma before creating tables, so fresh databases need no `VACUUM`.

Compaction after conversion. Incremental vacuum returns free pages but cannot merge half-empty B-tree pages: rewritten rows shrink in place, so after conversion `event_journal` of the fixture stays at 3.9 MiB for 0.1 MiB of payload (task 10.6). A second one-time full `VACUUM` therefore runs when both cursors are at their targets. Who runs it: the background maintenance step, as branch 3 (after conversion, before the incremental vacuum and `PRAGMA optimize`), not the next open. Reasons: it can only run once conversion has finished, and conversion is background work that spans opens, so an open cannot know when to do it; the step already owns the sequencing and the connection; and a retry after a failure is a later cycle of the same task. A later open still retries it, because the task starts again and finds the key unset.

- Completion is recorded as the row `compacted_after_conversion = 1` of `storage_maintenance`, written by code with an upsert; no migration, since `storage_maintenance` takes any key and readers ignore keys they do not know. Absence means not done. Migrations `0043`-`0047` are untouched. `VACUUM` cannot run inside a transaction, so the record is written after it: a process that stops between the two runs the `VACUUM` once more on its next open, which is harmless.
- Skipped when nothing was converted: if `parts_target` and `events_target` are both 0 (a fresh database) or the database is in memory, the key is written and no `VACUUM` runs. The check runs before any `VACUUM`, so an attempt that observes the marker skips it and a database converted in several opens one after another gets one. The decision is not coordinated across processes: two processes whose tasks read the marker before either has written it may both run the `VACUUM` (the second waits for the first's write lock or fails as busy and retries later); that is harmless, it only costs the time of a second `VACUUM`.
- Non-fatal: a failed `VACUUM` (busy, disk full) logs a warning with the duration and writes nothing; the step goes on. The task does not try again for an hour in this process (`COMPACT_RETRY`, kept in memory), so a failure that takes minutes (disk full) cannot recur every wake-up; `run_maintenance_to_completion`, an explicit request, clears the pause. The next open starts with no pause.
- The `VACUUM` logs the logical size (pages times page size) and free pages before, and the size after, and the duration. It needs free disk space of up to twice the database and holds the single connection for its whole duration, like the first one; the docs page says so.
- An idle step no longer opens a write transaction just to find that a table has nothing left to convert: `convert` reads the cursor first (DEV-9).

`configure_journal_durability` also sets `PRAGMA journal_size_limit = 67108864`.

Alternative: convert inside the migration. Rejected: it would parse every stored payload at startup, and an inline row is valid forever, so nothing forces it.

### D8. Smaller fixes

- Cut points (`session-history-truncation`): `delete_messages_after` and `fork_session_with_context` resolve the session and the message inside their transaction with `SELECT id, created_at FROM messages WHERE public_id = ?1 AND session_id = ?2`, fail with `InvalidOperation("Message not found: …")` when absent, and select by `(created_at, id)` row-value comparison, which `idx_messages_session_order` serves. The peer-only ownership check in the fork becomes unconditional.
- `EventJournal::max_session_seq` returns `SessionResult<i64>`. The trait default returns `Ok(0)`. `crates/agent-services/src/session_event_stream.rs` reports the error on the stream's durable writes, not on its open (the requirement says so since its amendment): `open` does no I/O, so the writer task marks the stream failed when the read fails; a failed stream numbers, stores and publishes nothing, answers every durable write with the storage error, reports no event tip (`resolved_tip` and `emit_ephemeral_seq` return `0`), counts as idle for retirement, and `EventSink::session_stream` replaces it on the next use, continuing after its floor (DEV-1). A producer that still holds the failed handle gets errors until it asks the sink again; producers take the handle per operation. Test doubles in `agent-services`, `agent-runtime` and `agent` forward the result.
- `parse_journal_row` returns the decode error through `rusqlite::Error::FromSqlConversionFailure` carrying the session id and `stream_seq`; `session_db_error` maps it to `SessionError::SerializationFailed { message, source }`, a variant added next to `SerializationError(String)` so the source is kept without changing the existing variant's shape (DEV-2).
- `get_recent_models_view` drops the `/ 1000`; `timestamp` is seconds.
- `get_session_list_meta_stats` reads the newest `llm_request_end` row per listed session with a correlated `ORDER BY stream_seq DESC LIMIT 1`, and passes ids with `json_each`.
- `mark_tool_results_compacted` becomes one `UPDATE message_parts SET content_json = json_set(content_json, '$.data.compacted_at', ?now)` filtered by session, `part_type = 'tool_result'`, the call id (guarded by `CASE WHEN json_valid(content_json)`), and `compacted_at` being null.
- `insert_batch` wraps each event in a savepoint, so one rejected event rolls back alone instead of forcing the batch to be redone one transaction per event. An error after which SQLite has rolled back the whole transaction (disk full, I/O) fails the whole batch at once, so no later event commits on its own.
- Statement cache capacity is raised to 64 and `prepare_cached` is used in `insert_journal_event`, `add_message`, `get_history`, the session list and its meta stats, and the content store.
- `add_message` resolves the session and parent message inside its `IMMEDIATE` write transaction, one blocking call instead of three.
- The session list reads the parent's public id, the first intent and the fork count with correlated scalar subqueries on keys, the fork count `INDEXED BY idx_sessions_parent`, so its plan does not depend on table statistics (DEV-11).
- One row mapper each for `RevertState`, `RemoteSessionBookmark` and `CustomModel` in `row_parsers.rs`; id lists are passed with `json_each` everywhere; the duplicated SQL branch in `get_session_list_view_with_lifecycle` is removed; `SqliteKnowledgeStore::run_blocking` calls `blocking::with_conn_as`, the form of `blocking::with_conn` that is generic over the error type (`with_conn` is a call of it with `SessionError::TaskFailed`), so one spawn-and-lock helper remains (DEV-8).
- Migration `0047` drops twelve indexes after checking, per index, that a unique constraint or a longer index on the same leading columns exists: `idx_sessions_public_id`, `idx_tasks_public_id`, `idx_delegations_public_id`, `idx_messages_public_id`, `idx_session_execution_configs_session`, `idx_dotagents_automation_bindings_session`, `idx_intent_session`, `idx_llm_configs_provider_model`, `idx_knowledge_entries_scope`, `idx_knowledge_consolidations_scope`, `idx_progress_session` (covered by `idx_progress_kind(session_id, kind)`) and `idx_custom_models_provider` (covered by `UNIQUE(provider, model_id)`); the last two were found by `upgraded_schema_equals_fresh_schema` (DEV-7). An index whose cover is missing is kept and reported.

### D9. Read speed is left as it is

The review compared layouts on a generated 50 MB session (6,000 events, 1,000 with a 48 KiB result) in in-memory SQLite. SQL time only; Rust decoding was not measured. The `session_load` benchmark later measured it (DEV-10): resolving shared content made full journal reads up to twice as slow as before this change, mostly by serializing each substituted event and parsing it again; reads now decode each row in one pass (D4, read path), 9-11% slower than before this change on that benchmark, the cost of fetching the shared content.

| Operation | Text JSON (today) | SQLite JSONB | Small row, body in a side table | Real column |
|---|---|---|---|---|
| Read every event of the session | 27 ms | 30 ms | 0.75 ms | n/a |
| One small field from every row | 12.4 ms | 1.7 ms | 1.4 ms | 0.15 ms |
| One tool call's result by id | 11.6 ms | 1.6 ms | n/a | 0.04 ms |

Decisions:

- Payloads stay text JSON. JSONB saved no space (50.4 MB against 50.5 MB), did not speed up full reads, and would need converting back to text for serde on every read.
- Shared content is resolved on every read (D4). A layout that leaves bodies out of the row and lets a read skip them was considered and not chosen: nothing measured shows reads to be a problem, and it would add read methods to `EventJournal` and change `crates/agent-services/src/session/history_window.rs`.

Found in review and deferred, in the order to look at if session loads become slow:

1. `summarize_history` (`history_window.rs`) reads and decodes the whole journal on every windowed load, called from `crates/agent-runtime/src/session/load_snapshot.rs` and `crates/agent-runtime/src/delegation/core.rs`.
2. `find_tool_content` (`history_window.rs`) decodes events from the start of the journal until it meets the call id. A `tool_call_id` column with a partial index would make it a point read.
3. `read_window` decodes each event in full, truncates it, then serializes it again to count its bytes.
4. `get_history` loads the content of tool results marked compacted, which `AgentMessage` then replaces with a placeholder for the model (`crates/agent-core/src/model.rs`).

## Risks / Trade-offs

- [The first open after upgrade copies the whole journal and then runs `VACUUM`; on a multi-gigabyte database this can take minutes] → Log the start, the database size and the duration of both; the 300 s wait in D2 keeps a second process from failing meanwhile. Task 5.6 measured it on a 1.00 GiB generated database (253,000 events of about 4 KiB, macOS, local SSD): migrations 8.2 s, then `VACUUM` 4.0 s, file 1.97 GiB before and 0.97 GiB after `VACUUM`. The copy needs room for about twice the journal until `VACUUM` returns it.
- [A second full `VACUUM` after conversion blocks the only connection and needs free space again] → Same failure handling as the first (D7 "Compaction after conversion"): a warning, no record, a retry after an hour and on the next open. Measured on a copy of the user's database (task 10.6; 4538.93 MiB compacted snapshot, release build, local SSD): migrations `0045` and `0047` 5.6 ms, first-open `VACUUM` 19.4 s, conversion 52.5 s of step time (13,211 steps; about 11 minutes more with the 50 ms pause of the background task, during which the database is usable), `VACUUM` after conversion 13.1 s, file 5000 MiB before it and 3112.64 MiB after it. So the first start on a database of this size blocks for about 20 s at the open and about 13 s later in the session (the `VACUUM` also holds the write lock, so another process writing to the same file meanwhile fails as busy after its 5 s busy timeout), and converts for roughly 12 minutes in the background. The live file is larger (7.19 GB with free pages, 2.1 GB log): its first `VACUUM` reads and writes more, and takes longer than the 19 s of the compact copy; that figure is not measured.
- [`VACUUM` needs free disk space of up to twice the database: a temporary copy, then the copy written back through the write-ahead log] → Its failure is not fatal; the database stays usable in its previous size and the next open retries.
- [An older build cannot open an upgraded database] → Marked **BREAKING** with a CHANGELOG entry; rollback is restoring a copy of the file taken before the upgrade. The first-open log line says so.
- [A bug in `intern` or `resolve` would corrupt stored history] → Property test over generated parts and events (random strings around the threshold, control characters, reference look-alikes); `content_store::verify` runs at the end of every content-store test; conversion is checked by comparing every session's decoded history and events before and after.
- [Reads of shared rows cost a `Value` parse and a blob fetch] → Batched per history read, skipped for rows without references. Task 7.7 compares `get_history` on the `session-prompt-records` / "Large tool output does not slow prompt records" fixture and must stay within its 250 ms bound.
- [A text that occurs once costs more shared than inline] → About 125 bytes per such text by the estimate in D4: at most about 49% of the text at the chosen threshold of 256 bytes (12% at 1024). The report's net figures include this loss, and task 1.4 lowered the threshold to 256 because the net saving grew.
- [The saving is smaller than the review's "two to three copies" suggested] → Copies that differ in form are not shared (D4). The report states the real figure before the content store is built, and task 10.6 records the figure after.
- [Background work on the only connection competes with user operations] → Steps are bounded to 200 rows or 4 MiB and separated by 50 ms; `session-event-stream` latency scenarios are re-run with conversion active (task 8.5).
- [Deleting a session now removes its cost records] → Chosen by the user; `llm-cost-accounting` already excludes deletion from its guarantee. Called out in CHANGELOG.
- [Deleting and recreating a session id resets its history epoch to 0] → A peer holding a copy from before the deletion could treat it as current. Only tests and imports reuse ids; noted in the delete documentation.
- [Raw SQL in tests and tools outside the crate reads the old journal columns] → `crates/agent/benches/event_emit.rs`, `crates/agent/src/runtime_tests/remote_session_actor_ref.rs`, `crates/agent-runtime/src/session/load_snapshot.rs` and `crates/agent-runtime/src/acp/stdio.rs` are checked in group 10. Only `event_emit.rs` and `load_snapshot.rs` read journal columns and were updated; the other two use raw SQL on `message_parts` only (task 10.1).
- [The cleanup of earlier deletions is conservative] → Relayed events of an id with neither a session nor a bookmark are kept by `0043`, although a dismissal from now on removes them. Planning did not establish that every relayed session in use has a bookmark (for example sessions run by a remote delegate), so the migration does not treat a missing bookmark as proof of dismissal.
- [A remote sync that is already running when a session is dismissed can write after the dismissal] → `dismiss_remote_session` stops the relay attachment before removing the bookmark, but a history page or backfill request already in flight still calls `append_durable_from_source` and `advance_remote_sync_cursor`, which recreate the `journal_sessions` row, events and cursor for the dismissed id. Not fixed by refusing writes without a bookmark, because relayed sessions without a bookmark exist (see the cleanup risk above). Known gap, accepted by the user (task 5.8): the dismissal does not wait for in-flight syncs and the runtime sync code is unchanged; the leftover is an orphan that the next dismissal or a later cleanup removes.
- [Dismissing a remote session now discards its local copy] → Attaching again transfers the history from the owner again. If the owner is gone, the copy cannot be recovered. Called out in CHANGELOG.

## Migration Plan

Five `Atomic` migrations appended to `MIGRATIONS`, each a no-op on a schema that `init_schema` already created in final form (except `0044`, which always converts the journal that `init_schema` still creates in the old shape, DEV-3; `0045`, which always creates the content store, DEV-6; and `0047`, which on a fresh database drops `idx_dotagents_automation_bindings_session`, `idx_knowledge_entries_scope` and `idx_knowledge_consolidations_scope`, created by released legacy steps after `init_schema`):

| Version | Does | No-op when |
|---|---|---|
| `0043_remove_deleted_session_leftovers` | Deletes journal rows, sidecar rows and profile bindings of ids with no `sessions` row and no bookmark, where no row of that id has `source_node_id` set | nothing matches |
| `0044_event_journal_rekey` | Creates `journal_sessions`, builds the new `event_journal` by `INSERT ... SELECT`, drops the old table and `event_journal_seq`, creates the indexes, seeds `sqlite_sequence` | `event_journal` already has `session_ref` |
| `0045_content_store` | Creates `content_blobs`, both link tables, their triggers and `storage_maintenance` with the conversion targets, on fresh and old databases alike (DEV-6) | never: every statement is `IF NOT EXISTS` / `OR IGNORE`, and on a fresh database the targets are 0 |
| `0046_sessions_fts_rebuild` | Recreates `sessions_fts` and its triggers, repopulates | `sessions_fts` is already `contentless_delete` |
| `0047_drop_redundant_indexes` | Drops the twelve indexes of D8 after the cover check (DEV-7) | the indexes are absent (not the case on a fresh database, see above) |

The cleanup runs first so the rebuild does not copy rows it would then delete.

Released before the change was complete: `0043`, `0044` and `0046`, exactly as written by the first coder (`0044` converting fresh databases too, see DEV-3), were applied to the user's live database by a build of the work in progress. The user chose to roll forward. These three are frozen like every other released migration: their SQL and behaviour are not edited, and any later fix goes into a new migration or works with a database that already has them. Databases in the field therefore record `0046` without `0045`; the runner decides per version whether a step is recorded (not by the highest version), so `0045` is applied on the next open after it is added (`missing_lower_version_is_applied_after_a_higher_one`).

`init_schema` is updated to the final schema in the same change (it sets `auto_vacuum`, creates the `contentless_delete` search index and no longer creates the twelve indexes), except the event journal (D3, DEV-3) and the content store tables, which `0045` creates after `0044` has rebuilt the journal that `event_blobs` references (DEV-6). The three indexes that legacy steps create are removed by `0047`. `tests/fixtures/schema_0001_baseline.sql` stays as it is. `legacy_baseline_upgrade_matches_fresh_install` and `existing_database_opens_after_crate_split` must pass unchanged in intent; their raw SQL on journal columns is updated.

After migrations, on the same open: `auto_vacuum` switch and one `VACUUM` (D7). Afterwards, in the background: content conversion, then the compacting `VACUUM` (once), then incremental vacuum.

Rollback: restore a copy of the database file taken before the upgrade. There is no down migration.
