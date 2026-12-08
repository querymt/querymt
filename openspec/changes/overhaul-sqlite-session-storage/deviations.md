# Deviations

## DEV-1: Stream open failure is reported through the writes, not through a fallible open
- Ref: tasks.md 3.3; design D8 ("`session_event_stream.rs` propagates the error from stream open"); session-storage-reliability / "A failed sequence read is not replaced by zero"
- Planned: propagate the `max_session_seq` error "from stream open".
- Implemented: `SessionEventStream::open`/`new` do no I/O and are called from many synchronous sites (the base is read by the writer task), so their signatures are unchanged. When the read fails the writer marks the stream failed (`SessionEventStream::is_failed`), publishes nothing, and answers every durable write with the storage error (the first with the original `SessionError`, later ones with a `SessionError::Database` of the same kind carrying the message). `EventSink::session_stream` replaces a failed stream on the next use, continuing after the failed stream's floor. Tasks waiting for the base are woken instead of hanging. Ephemeral events emitted on a failed stream are held and never published.
- Why: making `open` async and fallible would change roughly 40 call sites in four crates for the same observable result (the open attempt returns the error, nothing is numbered or published, a later open starts at max(N, F) + 1).
- Contradicts a requirement or design decision: yes, the requirement as first written ("opening the session's event stream returns that database error"); the requirement and its scenario in specs/session-storage-reliability were amended to the behaviour above (the error surfaces on durable writes; a subscriber receives nothing from the failed stream).
- Status: accepted
- Follow-up from review: the prompt reply's event tip is taken as the larger of the prompt's handle and the session's current stream (`session_actor`), so a run that continued on a replacement stream does not reply with tip 0; and a prompt whose `PromptReceived` event cannot be stored removes its just-stored user message before failing, so a retry does not store it twice. Keyed retries with a receipt are unchanged.
- Ruling: accepted. The scenarios' observable outcomes hold (the first awaited use returns the database error, nothing is numbered, stored or published, the next stream starts at max(N, F) + 1, F being the session's floor of numbers already issued). Review completed the failure state: a failed stream counts as idle so `retire_session_stream` releases it (`failed_stream_is_retired_and_replaced`), its retired tip is its floor, and both `emit_ephemeral_seq` and `resolved_tip` return `0`, so a prompt reply carries no event tip that is never published (`failed_stream_reports_no_ephemeral_tip`). A producer that keeps the failed handle gets errors until it asks the sink again; production producers take the handle per operation (`main_attempt_operation`, `compaction_ledger`, the per-prompt handle in `session_actor`), so they recover on their next operation. design.md D8 updated.

## DEV-2: Undecodable stored event uses a new `SessionError::SerializationFailed` variant
- Ref: tasks.md 3.4; design D8 (`session_db_error` maps it to `SessionError::SerializationError` "with the source kept"); session-storage-reliability / "Corrupt event names itself"
- Planned: a `SessionError::SerializationError` that keeps the decode error as its source.
- Implemented: `SessionError::SerializationError(String)` has no place for a source, and changing its shape would break every constructor and match on it. A new variant `SessionError::SerializationFailed { message, source }` (core, `#[non_exhaustive]` enum) carries the message naming the session and `stream_seq` and the decode error as source; `parse_journal_row` raises it through `rusqlite::Error::FromSqlConversionFailure` and `session_db_error` maps it. `SerializationError(String)` is unchanged. `LLMError` conversion handles the new variant like the old one.
- Why: keeps the public enum source-compatible while giving the scenario's source chain.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The requirement asks for a serialization error with the decode error as source, which the new variant gives (`corrupt_event_names_itself`); the existing variant is unchanged. design.md D8 updated.

## DEV-3: `init_schema` keeps the old journal shape; `0044` converts fresh databases too
- Ref: tasks.md 5.2; design D3 and Migration Plan ("`init_schema` is updated to the final schema", `0044` "no-op when `event_journal` already has `session_ref`")
- Planned: `init_schema` creates the D3 journal; `0044` is a no-op on a fresh database.
- Implemented: `init_schema` still creates the old `event_journal` and `event_journal_seq`; `0044_event_journal_rekey` converts the (empty) table on a fresh database exactly as on an old one, and keeps its `session_ref` guard. Fresh and upgraded databases therefore end in the same schema.
- Why: legacy steps `0015`, `0024` and `0032` run after `init_schema` on a fresh database and create indexes on `event_journal(session_id, ...)`; they cannot be edited (only `0026` may be), and would fail on the new shape. Same reason `todo_plan::recompute_todo_plan` (called by legacy `0041`) reads both journal shapes.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. No spec requirement depends on `init_schema` creating the final journal; fresh and upgraded databases end in the same schema. `0044` is also released (see DEV-5), so this shape is now fixed. design.md D3 and Migration Plan updated.

## DEV-4: Test connections use the migrated schema
- Ref: tasks.md 5.3/5.7; proposal "`test-support` helpers updated"
- Planned: not specified beyond updating helpers.
- Implemented: `sqlite_storage::migrate_for_test` (cfg test / `test-support`) runs `init_schema` plus all migrations; `test_support::sqlite_conn_with_schema` and `session/repo_tests.rs` `open_db` use it instead of `init_schema`, because `delete_session` now touches `journal_sessions` and the sidecar tables that `init_schema` alone does not create. Two legacy-migration tests (`migration_0024_backfills_...`, `todo_plan_migration_backfills_...`) now build their pre-upgrade database from the steps before `0043`, because their raw SQL writes the old journal shape.
- Why: needed for the delete path and `0044`.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Follows from DEV-3 (the final journal exists only after the migrations) and matches the proposal's "`test-support` helpers updated". The two legacy tests still assert what they did; only their pre-upgrade fixture stops before `0043`.

## DEV-5: Migrations `0043`, `0044` and `0046` are released and frozen
- Ref: design Migration Plan; openspec/config.yaml (released migrations are not edited)
- Planned: the change's migrations are released with the finished change.
- Implemented: a build of this work in progress ran `0043_remove_deleted_session_leftovers`, `0044_event_journal_rekey` and `0046_sessions_fts_rebuild`, exactly as they stand now, on the user's live database. The user chose to roll forward. The three are frozen: their SQL and behaviour are not edited; a later fix goes into a new migration or must work on a database that already has them. Databases in the field record `0046` without `0045`; the runner checks each version on its own, so `0045` is applied on the next open once it exists (`missing_lower_version_is_applied_after_a_higher_one`).
- Why: decided by the user after the migrations ran on the live database.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted on the user's decision; design.md Migration Plan records it.

## DEV-6: `init_schema` does not create the content store; `0045` creates it for fresh and old databases
- Ref: tasks.md 6.2 ("Update `init_schema` and add `Atomic` migration `0045_content_store`"); design Migration Plan ("`init_schema` is updated to the final schema", `0045` "no-op when `content_blobs` exists")
- Planned: `init_schema` creates `content_blobs`, both link tables, both triggers and `storage_maintenance`; `0045` is a no-op on a fresh database.
- Implemented: `init_schema` is unchanged for these objects. `migration_0045_content_store` creates them (all `IF NOT EXISTS` / `OR IGNORE`) on fresh and old databases alike, after `0044` in `MIGRATIONS` and before `0046`. The conversion targets are read from `message_parts` and `event_journal` when it runs.
- Why: `event_blobs` references `event_journal(stream_seq)`. `init_schema` still builds the old journal (DEV-3) and the frozen `0044` (DEV-5) drops and rebuilds that table, so a link table created in `init_schema` would sit across that rebuild on fresh databases but not on databases that already ran `0044`. Databases in the field record `0046` without `0045` (DEV-5), so `0045` has to create the tables there anyway; one code path makes fresh and upgraded databases identical (`legacy_baseline_upgrade_matches_fresh_install` passes; `content_store_is_added_to_a_database_that_recorded_0046_without_0045` covers the released shape).
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. No spec requirement depends on `init_schema` creating the content store; the requirements are on the upgraded and fresh results, which are identical (`legacy_baseline_upgrade_matches_fresh_install`). It follows from DEV-3 and DEV-5 like DEV-4 did, and `0045` must run on released databases anyway. Review checked `0045` on the released shape (`0046` recorded without `0045`): the targets are the highest part id and `stream_seq` at that open, every later part takes an id above the target (`INSERT_PART_SQL`, used by every writer of `message_parts`) and every later event a higher `stream_seq` (`AUTOINCREMENT`). Readers now treat rows in `(done, target]` as plain text (design D4), so rows written by the released build read back exactly before conversion and after it. design.md Migration Plan updated (the `0045` row, the `init_schema` sentence). Confirmed by the second review: `git diff 868cd3c51` of `migrations.rs` only adds `0045` (frozen `0043`, `0044`, `0046` unchanged); the only requirement on the schema (`session-database-upgrade / Upgraded and fresh databases have the same schema`) holds because both take the same `0045` path; design D7 now bounds conversion to `(done, target]` so rows written after `0045` are never interned twice.

## DEV-7: `0047` drops twelve indexes, not ten
- Ref: tasks.md 9.1; design D8 (last bullet) and Migration Plan (`0047` "Drops the ten indexes after the cover check")
- Planned: `0047_drop_redundant_indexes` drops the ten listed indexes.
- Implemented: it also drops `idx_progress_session` (`progress_entries(session_id)`, covered by `idx_progress_kind(session_id, kind)`) and `idx_custom_models_provider` (`custom_models(provider)`, covered by `UNIQUE(provider, model_id)`), each after the same cover check. Both were found by `upgraded_schema_equals_fresh_schema`, which asserts the requirement of `session-database-upgrade / Upgraded schema equals fresh schema` that no index duplicates a unique constraint or another index of its table: with only the ten dropped the test fails on these two. `init_schema` no longer creates any of the twelve.
- Why: the requirement is stated for every index; the design list was incomplete.
- Contradicts a requirement or design decision: no (it completes the requirement; design D8's list is the part that is extended)
- Status: accepted
- Ruling: accepted. The requirement `session-database-upgrade / Upgraded schema equals fresh schema` forbids any index that duplicates a unique constraint or another index of its table; with only the ten of D8 dropped, `progress_entries(session_id)` repeats the leading column of `idx_progress_kind(session_id, kind)` and `custom_models(provider)` the leading column of `UNIQUE(provider, model_id)`, so dropping them is what the requirement asks. Both go through the same per-index cover check, so a database whose cover is missing keeps them (`index_without_its_cover_is_kept`). `0047` is new; the frozen `0043`-`0046` are unchanged (`git diff b16e620a6` of `migrations.rs` only adds `0047`). design.md D8 and the Migration Plan row of `0047` now list twelve indexes.

## DEV-8: `SqliteKnowledgeStore::run_blocking` calls a generic sibling of `blocking::with_conn`
- Ref: tasks.md 9.3; design D8 ("`SqliteKnowledgeStore::run_blocking` calls `blocking::with_conn`")
- Planned: the knowledge store calls `blocking::with_conn`.
- Implemented: `with_conn` returns `SessionResult` and maps a failed task to `SessionError::TaskFailed`; the knowledge store's closures return `KnowledgeError`. `blocking.rs` gains `with_conn_as(conn, f, join_error)`, generic over the error type, and `with_conn` is now a one-line call of it. The knowledge store calls `with_conn_as` and keeps its message `Knowledge task execution failed: ...`. One implementation of the spawn-and-lock helper remains.
- Why: the two error types are unrelated and neither crate-level conversion exists.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The intent of D8 (one spawn-and-lock helper instead of a copy in the knowledge store) is met: `with_conn` is a call of `with_conn_as`, the knowledge store calls `with_conn_as` with its own join-error mapping and keeps its message. No requirement concerns this helper. design.md D8 now names `blocking::with_conn_as`.

## DEV-9: An idle conversion pass reads its cursor before taking the write lock
- Ref: tasks.md 8.8; design D7 (`maintenance_step`: "does one bounded unit in one transaction")
- Planned: not specified; `convert` opened `BEGIN IMMEDIATE` on every call, also when the cursor was already at its target.
- Implemented: `convert` first reads `*_done` and `*_target` without a transaction and returns at once when nothing is left; only then does it open the transaction (and re-reads inside it). Behaviour with work left is unchanged.
- Why: with the new compaction branch behind conversion, an idle step on a busy database failed at `BEGIN IMMEDIATE` before the compaction was tried, and every idle cycle took the write lock for nothing. Found by `failed_compaction_is_not_fatal_and_is_retried`.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The early return needs no lock to be safe: `*_target` is fixed by the migration and `*_done` only grows, so `done >= target` read outside a transaction stays true, and a stale "work left" is caught by the re-read inside `BEGIN IMMEDIATE`, which still decides what is converted. A row is therefore still visited once and its update and the cursor advance are still one transaction (D7); only the no-op path changed. design.md D7 ("Compaction after conversion", last bullet) records it.

## DEV-10: Shared content costs less to read and write; projection events share from 1024 bytes
- Ref: design D4 (read path, blob ids, `SHARE_MIN_BYTES`), D9; session-storage-footprint / "Large content is stored once"
- Planned: every part and event shares strings from 256 bytes; reads substitute references in a `Value`, then `from_value`; blob ids come from one upsert.
- Implemented: (1) journal reads went through `resolve_many`, which serialized each substituted event and parsed it again; they now use `content_store::decode_rows::<AgentEventKind>`, the generic form of the former `decode_parts`, so events decode like parts. Both then moved to a one-pass typed decoder (`content_store/decode.rs`, design D4 read path) that deserializes the stored text straight into the target type and gives the target each reference's content; the `Value` path remains for the rows it cannot decode the same way and for every error. Journal reads hand each decoded event to the caller instead of copying it through intermediate vectors. (2) Substitution moves a blob's content into its last reference in a batch instead of copying it. (3) `blob_id` reads the hash first and upserts only on a miss. (4) Projection events (`intent_updated`, `task_created`, `task_updated`, `task_status_changed`, `decision_recorded`, `alternative_recorded`, `progress_recorded`, `artifact_recorded`, `delegation_requested`) share strings from `SHARE_ALWAYS_BYTES` = 1024 instead of 256; every other part and event keeps 256.
- Why: the `session_load` benchmark (main against this branch, one run each) showed full journal reads 55-107% slower than before the change (`primitive/audit_view` 4.35 ms against 8.9 ms at 4,183 events). Profiling put the cost in building and re-serializing `serde_json::Value` trees (`preserve_order` makes every object an `IndexMap`), in copying blob strings, and in resolving strings of projection events, whose text is held again only by its own table and never deduplicates. The upsert rewrote an existing blob row and logged a page on every hit (50 µs against 3 µs for the read, measured on SQLite 3.54), part of a 11-15% slowdown of `turn_step`.
- Result (same machine, main against this branch, one run each; the machine was loaded during part of the runs): `primitive/audit_view` +9-11% after the one-pass decoder (+20-35% with the `Value` path, +74-107% before the fix), `acp/core_cold` +2-6%, `acp/replay_cold` 0-6%; `turn_step` within run-to-run noise of main (-12% to +9%); `event_emit` production stays 16-37% faster than main. Profiled, what remains is the second query that fetches the blobs (about 18% of a full journal read) and the scan for reference ids (about 4%): the price of storing shared content once.
- Contradicts a requirement or design decision: no. The requirement bounds are kept: text of 1024 bytes or more is shared in every part and event, text under 128 bytes stays inline. Readers do not depend on the threshold, so rows written with either threshold read back the same.
- Status: proposed

## DEV-11: `PRAGMA optimize` waits an hour after open and checks every table; the session list does not depend on statistics
- Ref: design D7 (step 4), D8 (session list)
- Planned: `PRAGMA optimize` at most once an hour, the first on the first idle step.
- Implemented: the first run is on an eligible maintenance step no earlier than one hour after the storage opened, and the pragma is `PRAGMA optimize=0x10012` (every table, with SQLite's default analysis row limit kept, so a run stays short while it holds the storage connection). The session list query reads the parent's public id and the first intent with scalar subqueries instead of joins, and the fork count with `INDEXED BY idx_sessions_parent`.
- Why: on a new database the first idle step ran right after the first rows were written, and recorded `sessions` as one row. SQLite then planned the session list with a scan of `sessions` per listed session for the parent join and the fork count: `session_list_view` at 500 sessions took 11.7 ms instead of 0.82 ms in 3 of 9 runs, depending on whether the step ran before the benchmark seeded its sessions. A plain `optimize` does not analyze a table the connection has not queried, so the stale statistics stayed. With the rewritten query the plan is the same with stale, fresh or no statistics (0.83 ms with the stale statistics, same rows).
- Contradicts a requirement or design decision: no
- Status: proposed
