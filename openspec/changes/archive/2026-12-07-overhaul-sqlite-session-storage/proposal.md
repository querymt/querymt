# Proposal

## Why

A review of `querymt-agent-sqlite` found that session search returns stale and wrong hits, a deleted session keeps its whole event journal, an interrupted or concurrent upgrade can leave a database that no longer opens, and conversation content is stored two to three times (message parts, journal payloads, and again in every fork). Tool definitions are stored again for every session, and again in the journal each time a session is loaded and runs a turn. The database only grows: nothing returns freed pages to the file system.

The search and query-plan findings were reproduced against SQLite 3.54 with the crate's own DDL. The size of the storage saving was not measured, because the repository holds no realistic database. The change starts with a storage report run on a real database; its result sets the size above which text is shared and gives the before and after figures. The storage work is done whatever the report shows. (Measured since: tasks 1.3 and 10.6 in tasks.md.)

## What Changes

Correctness:

- Session search reflects the current name, working directory and title, and never returns a deleted session or another session's old text.
- Deleting a session removes all of its stored data: the event journal, cost records, history epoch, remote sync state and profile binding. Today only the session row and its cascaded tables go. **BREAKING** for anything that read journal or cost rows of a deleted session.
- Dismissing a remote session (removing its bookmark) removes this node's copy of that session's events and sync state. **BREAKING** for anything that loaded a dismissed remote session from the local copy.
- A one-time cleanup removes the leftovers of sessions deleted in the past.
- Each schema migration is applied and recorded atomically, and two processes starting on the same database both start successfully.
- A database whose upgrade stopped between an earlier step and its record opens again. This edits one released migration, `0026_pending_fork_isolation`, to `CREATE TABLE IF NOT EXISTS`; the resulting schema is unchanged.
- Rewinding and forking cut history at the chosen message's position in message history order, and reject a message that belongs to another session.
- Storage read failures are reported instead of being replaced by a default: the highest stored event number, session search, and an event that cannot be decoded.
- Recent-model usage reports the real last-used time (today it reports January 1970).
- Journal range reads, the remote sync cursor read, the session list statistics and the recent-model read use indexes instead of reading a session's or the database's whole journal.

Storage:

- Large text (tool arguments, tool results, assistant text, prompts) is stored once per database and shared by message parts, journal events and forks, wherever the text is byte-for-byte the same. Reads return exactly what was written.
- A tool definition is stored once per database, in all three places it is recorded: a session's stored tool list, a tool change, and the tools-available event written at the first turn after each load of a session.
- **BREAKING** (session DB schema): the event journal is rebuilt with integer session keys and the global sequence as its primary key; two unused indexes, the sequence counter table and a duplicate timestamp column go away. Twelve indexes that duplicate a unique constraint or another index are dropped (design D8, DEV-7). A build from before this change cannot open an upgraded database.
- Existing databases convert their stored content in the background after upgrade, in small steps, without blocking startup, and are compacted by one full `VACUUM` once conversion has finished.
- Freed space is returned to the file system, and the write-ahead log is capped.

Code:

- One row mapper per stored type, one way to pass id lists, statement caching on the hot paths, and id resolution inside the transaction that uses it.
- **BREAKING** (public Rust API, `querymt-agent-core`): `EventJournal::max_session_seq` returns `SessionResult<i64>` instead of `i64`.

## Non-goals

- Reading a fork's history through its parent. Forks keep their own message and event rows (required by `session-prompt-records` / "Forked sessions reference their own messages"); only the content behind those rows is shared.
- Compression of stored content.
- A second read connection or a connection pool.
- Removing the pass-through methods between `SessionStore` and the per-entity repositories, or merging the repositories.
- Changing the knowledge store's schema (entities and topics stored in both JSON and junction form).
- Removing, in the one-time cleanup, relayed events of sessions that have no bookmark. Only dismissals from now on remove them.
- Removing the progress entry and `progress_recorded` event written per tool call and per model response, journaled snapshot events, or repeated `provider_changed` events. `reduce-agent-harness-overhead` (proposal F) owns those; this change shares what such rows already hold and does not delete them.
- Removing the second copy of tasks, intents, decisions, artifacts and delegations, which are stored as a table row and again inside a journal event. The storage report measures them; they are left as they are.
- Faster reads. Reading the whole journal to summarise a session, scanning for one tool call's content and loading compacted tool results were found in review and are recorded in design.md as deferred.
- Changing ACP payloads, `#[typeshare]` types or the stored JSON shape of message parts and events as seen by readers. `ToolResult.tool_arguments` stays.
- Editing any released migration other than `0026_pending_fork_isolation`. This includes `0043`, `0044` and `0046` of this change, which a build of the work in progress applied to the user's database (DEV-5).

## Capabilities

### New Capabilities

- `session-storage-footprint`: how much space stored sessions take: large content and tool definitions stored once and shared across parts, events and forks, conversion of existing databases, and return of freed space.
- `session-deletion`: what deleting a session, or dismissing a remote session, removes from the session database, including the one-time cleanup of earlier deletions.
- `session-database-upgrade`: how a session database moves to a newer schema: atomic steps, concurrent starts, and preservation of stored history.
- `session-search`: which sessions a text search over stored sessions returns as names, directories and titles change.
- `session-history-truncation`: where rewind and fork cut a session's message history, and which message ids they accept.
- `recent-model-usage`: the per-workspace report of recently used models and when each was last used.

### Modified Capabilities

- `session-storage-reliability`: adds that storage read failures are reported to the caller instead of being replaced by a default value, and that one undecodable event names itself in the error.
- `session-event-stream`: adds that the reads behind lag and gap recovery are served from an index in event order.

## Impact

- Packages:
  - `querymt-agent-sqlite` (features: none; `test-support` helpers updated): schema, migrations, journal, session store, view store, new content store and maintenance step.
  - `querymt-agent-core` (features: none; `test-support` fakes updated): `EventJournal::max_session_seq` signature.
  - `querymt-agent-services` (features: none): callers and test doubles of `max_session_seq`.
  - `querymt-agent-runtime` (features `remote,oauth,plugin-loaders,api`): test doubles of `EventJournal`; session delete no longer needs to clean the journal itself.
  - `querymt-agent` (feature `dashboard-server`): facade build and downstream tests only.
- Session DB schema: one new forward-only migration group (journal rebuild, content tables, search index rebuild, index cleanup, orphan cleanup). **BREAKING**: not readable by older builds; rollback is restoring a pre-upgrade copy of the database file.
- New dependency: `sha2` in `querymt-agent-sqlite` (already in the workspace lock file through `querymt-agent-core`).
- No change to TOML/JSON config, hooks, middleware, ACP or provider wire shapes, the Extism contract, Python bindings or typeshare types. No `querymt-gpui` work.
- In-flight changes touching the same crate: `add-session-reference-previews` (bookmark and session lookups) and `reduce-agent-harness-overhead` (new part kinds stored as JSON; its open group 7 stops writing per-call progress records and journaled snapshot events). Neither changes the tables rebuilt here, the content store handles any part or event kind, and the two changes can land in either order.
- `CHANGELOG.md` "Unreleased": session delete removes journal and cost records, dismissing a remote session removes its local copy, the schema break, the shared content storage with its one-time `VACUUM`s, and the `max_session_seq` signature.
