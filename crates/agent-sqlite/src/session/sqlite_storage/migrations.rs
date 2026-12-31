//! Forward-only SQLite migrations for the session database.
//!
//! Rules:
//! - Released migrations are frozen snapshots. Never edit one: it does nothing
//!   on databases that already applied it. Every schema change needs a new
//!   migration appended to `MIGRATIONS`.
//! - `schema::init_schema` only runs through `0001_initial_reset`, i.e. on fresh
//!   installs. Any table, index, trigger or column added there must also get its
//!   own migration, or existing databases will lack it.
//! - `legacy_baseline_upgrade_matches_fresh_install` (tests.rs) enforces this by
//!   comparing a legacy-baseline upgrade against a fresh install.

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;
use time::OffsetDateTime;

use crate::session::schema;

/// How a migration step is applied.
///
/// `Legacy` steps (`0001`-`0042`) take the bare connection and are never
/// edited, so they cannot be made atomic with their record; the runner only
/// narrows the races around them. `Atomic` steps run, and are recorded in
/// `schema_migrations`, inside one `BEGIN IMMEDIATE` transaction, so an
/// interrupted step leaves no trace and two processes serialize on SQLite's
/// write lock.
#[derive(Clone, Copy)]
pub(super) enum MigrationFn {
    Legacy(fn(&mut Connection) -> Result<(), rusqlite::Error>),
    Atomic(fn(&Transaction) -> Result<(), rusqlite::Error>),
}

pub(super) struct Migration {
    pub(super) version: &'static str,
    pub(super) apply: MigrationFn,
}

impl Migration {
    /// Runs the step without recording it (tests). An `Atomic` step runs in a
    /// transaction that is committed.
    #[cfg(test)]
    pub(super) fn apply_raw(&self, conn: &mut Connection) -> Result<(), rusqlite::Error> {
        match self.apply {
            MigrationFn::Legacy(f) => f(conn),
            MigrationFn::Atomic(f) => {
                let tx = conn.transaction()?;
                f(&tx)?;
                tx.commit()
            }
        }
    }
}

/// Busy timeout held while migrations run: a second process waits for a long
/// step instead of failing with `SQLITE_BUSY`.
const MIGRATION_BUSY_TIMEOUT: Duration = Duration::from_secs(300);
/// rusqlite's default busy timeout, restored once migrations are done.
const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) const MIGRATIONS: &[Migration] = &[
    Migration {
        version: "0001_initial_reset",
        apply: MigrationFn::Legacy(migration_0001_initial_reset),
    },
    Migration {
        version: "0002_drop_legacy_events",
        apply: MigrationFn::Legacy(migration_0002_drop_legacy_events),
    },
    Migration {
        version: "0003_message_source_model",
        apply: MigrationFn::Legacy(migration_0003_message_source_model),
    },
    Migration {
        version: "0004_add_session_kind",
        apply: MigrationFn::Legacy(migration_0004_add_session_kind),
    },
    Migration {
        version: "0005_add_scheduler_and_knowledge_tables",
        apply: MigrationFn::Legacy(migration_0005_add_scheduler_and_knowledge_tables),
    },
    Migration {
        version: "0006_add_knowledge_fts5",
        apply: MigrationFn::Legacy(migration_0006_add_knowledge_fts5),
    },
    Migration {
        version: "0007_intent_session_id_index",
        apply: MigrationFn::Legacy(migration_0007_intent_session_id_index),
    },
    Migration {
        version: "0008_remote_session_bookmarks",
        apply: MigrationFn::Legacy(migration_0008_remote_session_bookmarks),
    },
    Migration {
        version: "0009_sessions_browse_and_search_indexes",
        apply: MigrationFn::Legacy(migration_0009_sessions_browse_and_search_indexes),
    },
    Migration {
        version: "0010_profile_bindings",
        apply: MigrationFn::Legacy(migration_0010_profile_bindings),
    },
    Migration {
        version: "0011_session_runtime_bindings",
        apply: MigrationFn::Legacy(migration_0011_session_runtime_bindings),
    },
    Migration {
        version: "0012_task_and_intent_revisions",
        apply: MigrationFn::Legacy(migration_0012_task_and_intent_revisions),
    },
    Migration {
        version: "0013_session_provider_locks",
        apply: MigrationFn::Legacy(migration_0013_session_provider_locks),
    },
    Migration {
        version: "0014_session_control",
        apply: MigrationFn::Legacy(migration_0014_session_control),
    },
    Migration {
        version: "0015_event_source_identity",
        apply: MigrationFn::Legacy(migration_0015_event_source_identity),
    },
    Migration {
        version: "0016_remote_sync_progress",
        apply: MigrationFn::Legacy(migration_0016_remote_sync_progress),
    },
    Migration {
        version: "0017_delegate_assignments",
        apply: MigrationFn::Legacy(migration_0017_delegate_assignments),
    },
    Migration {
        version: "0018_dotagents_task_state",
        apply: MigrationFn::Legacy(migration_0018_dotagents_task_state),
    },
    Migration {
        version: "0019_dotagents_memory_source",
        apply: MigrationFn::Legacy(migration_0019_dotagents_memory_source),
    },
    Migration {
        version: "0020_dotagents_automation_bindings",
        apply: MigrationFn::Legacy(migration_0020_dotagents_automation_bindings),
    },
    Migration {
        version: "0021_normalize_session_cwd_slashes",
        apply: MigrationFn::Legacy(migration_0021_normalize_session_cwd_slashes),
    },
    Migration {
        version: "0022_session_lifecycle",
        apply: MigrationFn::Legacy(migration_0022_session_lifecycle),
    },
    Migration {
        version: "0023_session_pins",
        apply: MigrationFn::Legacy(migration_0023_session_pins),
    },
    Migration {
        version: "0024_event_journal_session_seq",
        apply: MigrationFn::Legacy(migration_0024_event_journal_session_seq),
    },
    Migration {
        version: "0022_worktree_workspaces",
        apply: MigrationFn::Legacy(migration_0022_worktree_workspaces),
    },
    Migration {
        version: "0023_revert_workspace_provenance",
        apply: MigrationFn::Legacy(migration_0023_revert_workspace_provenance),
    },
    Migration {
        version: "0024_delegation_isolation",
        apply: MigrationFn::Legacy(migration_0024_delegation_isolation),
    },
    Migration {
        version: "0025_workspace_archival",
        apply: MigrationFn::Legacy(migration_0025_workspace_archival),
    },
    Migration {
        version: "0026_pending_fork_isolation",
        apply: MigrationFn::Legacy(migration_0026_pending_fork_isolation),
    },
    Migration {
        version: "0027_workspace_provisioning_intent",
        apply: MigrationFn::Legacy(migration_0027_workspace_provisioning_intent),
    },
    Migration {
        version: "0028_workspace_result_captured_head",
        apply: MigrationFn::Legacy(migration_0028_workspace_result_captured_head),
    },
    Migration {
        version: "0029_workspace_source_cwd",
        apply: MigrationFn::Legacy(migration_0029_workspace_source_cwd),
    },
    Migration {
        version: "0030_workspace_handoff",
        apply: MigrationFn::Legacy(migration_0030_workspace_handoff),
    },
    Migration {
        version: "0031_workspace_handoff_keeps_marker",
        apply: MigrationFn::Legacy(migration_0031_workspace_handoff_keeps_marker),
    },
    Migration {
        version: "0032_event_journal_run_lifecycle_index",
        apply: MigrationFn::Legacy(migration_0032_event_journal_run_lifecycle_index),
    },
    Migration {
        version: "0033_event_journal_history_epoch",
        apply: MigrationFn::Legacy(migration_0033_event_journal_history_epoch),
    },
    Migration {
        version: "0034_remote_session_coverage",
        apply: MigrationFn::Legacy(migration_0034_remote_session_coverage),
    },
    Migration {
        version: "0035_knowledge_junction_tables",
        apply: MigrationFn::Legacy(migration_0035_knowledge_junction_tables),
    },
    Migration {
        version: "0036_revert_restore_failed",
        apply: MigrationFn::Legacy(migration_0036_revert_restore_failed),
    },
    Migration {
        version: "0037_session_message_read_indexes",
        apply: MigrationFn::Legacy(migration_0037_session_message_read_indexes),
    },
    Migration {
        version: "0038_remote_bookmark_fork_origin",
        apply: MigrationFn::Legacy(migration_0038_remote_bookmark_fork_origin),
    },
    Migration {
        version: "0039_delegation_origin",
        apply: MigrationFn::Legacy(migration_0039_delegation_origin),
    },
    Migration {
        version: "0040_peer_session_origin",
        apply: MigrationFn::Legacy(migration_0040_peer_session_origin),
    },
    Migration {
        version: "0041_session_todo_plans",
        apply: MigrationFn::Legacy(migration_0041_session_todo_plans),
    },
    Migration {
        version: "0042_workspace_result_publisher",
        apply: MigrationFn::Legacy(migration_0042_workspace_result_publisher),
    },
    Migration {
        version: "0043_remove_deleted_session_leftovers",
        apply: MigrationFn::Atomic(migration_0043_remove_deleted_session_leftovers),
    },
    Migration {
        version: "0044_event_journal_rekey",
        apply: MigrationFn::Atomic(migration_0044_event_journal_rekey),
    },
    Migration {
        version: "0045_content_store",
        apply: MigrationFn::Atomic(migration_0045_content_store),
    },
    Migration {
        version: "0046_sessions_fts_rebuild",
        apply: MigrationFn::Atomic(migration_0046_sessions_fts_rebuild),
    },
    Migration {
        version: "0047_drop_redundant_indexes",
        apply: MigrationFn::Atomic(migration_0047_drop_redundant_indexes),
    },
    Migration {
        version: "0048_missing_delegation_ends",
        apply: MigrationFn::Atomic(migration_0048_missing_delegation_ends),
    },
    Migration {
        version: "0049_generated_session_titles",
        apply: MigrationFn::Atomic(migration_0049_generated_session_titles),
    },
];

/// Generated titles below the manual name. Sessions stored before this change
/// count as attempted, so they never start an automatic title request.
fn migration_0049_generated_session_titles(tx: &Transaction) -> Result<(), rusqlite::Error> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'generated_title')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        tx.execute_batch(
            "ALTER TABLE sessions ADD COLUMN generated_title TEXT;
             ALTER TABLE sessions ADD COLUMN title_revision INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE sessions ADD COLUMN title_attempted INTEGER NOT NULL DEFAULT 0;
             UPDATE sessions SET title_attempted = 1;",
        )?;
    }
    tx.execute_batch(schema::GENERATED_TITLE_FTS_DDL)
}

/// Remove the journal events and per-session state that sessions deleted in the
/// past left behind (`session-deletion` / "Leftovers of earlier deletions are
/// removed once").
///
/// An id qualifies when it has no `sessions` row and no remote bookmark and no
/// journal event of it was relayed from another node (`source_node_id` set).
/// Relayed events of an id without a bookmark are kept: planning did not
/// establish that every relayed session in use has a bookmark. Runs before the
/// journal rebuild so that does not copy rows it would then delete. No-op when
/// nothing matches.
fn migration_0043_remove_deleted_session_leftovers(
    tx: &Transaction,
) -> Result<(), rusqlite::Error> {
    tx.execute_batch(
        "CREATE TEMP TABLE _leftover_session_ids (session_id TEXT PRIMARY KEY);
         INSERT OR IGNORE INTO _leftover_session_ids
         SELECT id FROM (
             SELECT session_id AS id FROM event_journal
             UNION SELECT session_id FROM event_journal_history_epoch
             UNION SELECT session_id FROM remote_session_sync
             UNION SELECT session_id FROM remote_session_coverage
             UNION SELECT session_id FROM remote_session_epoch
             UNION SELECT session_id FROM profile_bindings
         )
         WHERE id NOT IN (SELECT public_id FROM sessions)
           AND id NOT IN (SELECT session_id FROM remote_session_bookmarks)
           AND id NOT IN (SELECT session_id FROM event_journal WHERE source_node_id IS NOT NULL);
         DELETE FROM event_journal WHERE session_id IN (SELECT session_id FROM _leftover_session_ids);
         DELETE FROM event_journal_history_epoch WHERE session_id IN (SELECT session_id FROM _leftover_session_ids);
         DELETE FROM remote_session_sync WHERE session_id IN (SELECT session_id FROM _leftover_session_ids);
         DELETE FROM remote_session_coverage WHERE session_id IN (SELECT session_id FROM _leftover_session_ids);
         DELETE FROM remote_session_epoch WHERE session_id IN (SELECT session_id FROM _leftover_session_ids);
         DELETE FROM profile_bindings WHERE session_id IN (SELECT session_id FROM _leftover_session_ids);
         DROP TABLE _leftover_session_ids;",
    )
}

/// Rebuild `event_journal` keyed by an integer session reference and with the
/// global sequence as its rowid (design D3).
///
/// Legacy steps `0015`, `0024` and `0032` create indexes on
/// `event_journal(session_id, ...)`, so a fresh database still builds the old
/// table in `init_schema` and those steps, and this step converts it (an empty
/// copy). `event_id` becomes the 16-byte UUID; an id that is not a canonical
/// lowercase UUID is kept as text, which the reader returns unchanged.
/// `sqlite_sequence` is seeded from the old counter so the numbers of deleted
/// events are not issued again. No-op when `event_journal` already has
/// `session_ref`.
fn migration_0044_event_journal_rekey(tx: &Transaction) -> Result<(), rusqlite::Error> {
    let rekeyed: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('event_journal') WHERE name = 'session_ref')",
        [],
        |row| row.get(0),
    )?;
    if rekeyed {
        return Ok(());
    }
    tx.execute_batch(
        "CREATE TABLE journal_sessions (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             public_id TEXT NOT NULL UNIQUE
         );
         INSERT INTO journal_sessions (public_id)
         SELECT DISTINCT session_id FROM event_journal ORDER BY session_id;

         CREATE TABLE event_journal_new (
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
         INSERT INTO event_journal_new
             (stream_seq, session_ref, session_seq, timestamp, origin, source_node,
              source_node_id, source_seq, kind, event_id, payload_json)
         SELECT e.stream_seq, j.id, e.session_seq, e.timestamp, e.origin, e.source_node,
                e.source_node_id, e.source_seq, e.kind,
                CASE WHEN length(e.event_id) = 36
                          AND lower(e.event_id) = e.event_id
                          AND substr(e.event_id, 9, 1) = '-'
                          AND substr(e.event_id, 14, 1) = '-'
                          AND substr(e.event_id, 19, 1) = '-'
                          AND substr(e.event_id, 24, 1) = '-'
                          AND unhex(replace(e.event_id, '-', '')) IS NOT NULL
                          AND length(unhex(replace(e.event_id, '-', ''))) = 16
                     THEN unhex(replace(e.event_id, '-', ''))
                     ELSE e.event_id END,
                e.payload_json
         FROM event_journal e JOIN journal_sessions j ON j.public_id = e.session_id
         ORDER BY e.stream_seq;

         DROP TABLE event_journal;
         ALTER TABLE event_journal_new RENAME TO event_journal;

         INSERT INTO sqlite_sequence (name, seq)
         SELECT 'event_journal', 0
         WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'event_journal');
         UPDATE sqlite_sequence
         SET seq = MAX(seq, COALESCE((SELECT next_seq - 1 FROM event_journal_seq WHERE id = 1), 0))
         WHERE name = 'event_journal';
         DROP TABLE IF EXISTS event_journal_seq;

         CREATE INDEX idx_event_journal_session_seq
             ON event_journal(session_ref, stream_seq);
         CREATE UNIQUE INDEX idx_event_journal_session_order
             ON event_journal(session_ref, session_seq)
             WHERE session_seq IS NOT NULL AND source_node_id IS NULL;
         CREATE INDEX idx_event_journal_relayed_order
             ON event_journal(session_ref, session_seq)
             WHERE session_seq IS NOT NULL AND source_node_id IS NOT NULL;
         CREATE UNIQUE INDEX idx_event_journal_source_identity
             ON event_journal(session_ref, source_node_id, source_seq)
             WHERE source_node_id IS NOT NULL AND source_seq IS NOT NULL;
         CREATE INDEX idx_event_journal_run_lifecycle
             ON event_journal(session_ref, stream_seq)
             WHERE kind IN ('run_started', 'run_completed');
         CREATE INDEX idx_event_journal_request_end
             ON event_journal(session_ref, stream_seq)
             WHERE kind = 'llm_request_end';
         CREATE INDEX idx_event_journal_provider_changed
             ON event_journal(session_ref, stream_seq)
             WHERE kind = 'provider_changed';",
    )
}

/// Content store (design D4, D7): `content_blobs`, the two link tables with
/// their cleanup triggers, and `storage_maintenance` with the conversion
/// targets (the highest part id and journal number at upgrade time; rows
/// written afterwards are already shared).
///
/// Released databases record `0046` without `0045` (DEV-5); the runner applies
/// this step on their next open. It needs the journal of `0044` (the link table
/// references `event_journal(stream_seq)`), which precedes it in `MIGRATIONS`.
/// Every statement is `IF NOT EXISTS` / `OR IGNORE`, so it is a no-op where
/// the objects exist.
fn migration_0045_content_store(tx: &Transaction) -> Result<(), rusqlite::Error> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS content_blobs (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             hash BLOB NOT NULL UNIQUE,
             content TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS message_part_blobs (
             part_id INTEGER NOT NULL REFERENCES message_parts(id) ON DELETE CASCADE,
             blob_id INTEGER NOT NULL REFERENCES content_blobs(id),
             PRIMARY KEY (part_id, blob_id)
         ) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS idx_message_part_blobs_blob ON message_part_blobs(blob_id);
         CREATE TABLE IF NOT EXISTS event_blobs (
             stream_seq INTEGER NOT NULL REFERENCES event_journal(stream_seq) ON DELETE CASCADE,
             blob_id INTEGER NOT NULL REFERENCES content_blobs(id),
             PRIMARY KEY (stream_seq, blob_id)
         ) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS idx_event_blobs_blob ON event_blobs(blob_id);
         CREATE TRIGGER IF NOT EXISTS message_part_blobs_cleanup
         AFTER DELETE ON message_part_blobs
         BEGIN
             DELETE FROM content_blobs
             WHERE id = old.blob_id
               AND NOT EXISTS (SELECT 1 FROM message_part_blobs WHERE blob_id = old.blob_id)
               AND NOT EXISTS (SELECT 1 FROM event_blobs WHERE blob_id = old.blob_id);
         END;
         CREATE TRIGGER IF NOT EXISTS event_blobs_cleanup
         AFTER DELETE ON event_blobs
         BEGIN
             DELETE FROM content_blobs
             WHERE id = old.blob_id
               AND NOT EXISTS (SELECT 1 FROM message_part_blobs WHERE blob_id = old.blob_id)
               AND NOT EXISTS (SELECT 1 FROM event_blobs WHERE blob_id = old.blob_id);
         END;
         CREATE TABLE IF NOT EXISTS storage_maintenance (
             key TEXT PRIMARY KEY,
             value INTEGER NOT NULL
         );
         INSERT OR IGNORE INTO storage_maintenance (key, value) VALUES
             ('parts_target', COALESCE((SELECT MAX(id) FROM message_parts), 0)),
             ('parts_done', 0),
             ('events_target', COALESCE((SELECT MAX(stream_seq) FROM event_journal), 0)),
             ('events_done', 0);",
    )
}

/// Rebuild the session search index so it follows renames, moves and deletes
/// (design D6). The old index was contentless without `contentless_delete`,
/// and its triggers issued `'delete'` without the old column values, which
/// removes nothing: renamed and deleted sessions stayed searchable, and a new
/// session reusing a deleted rowid inherited its text. The table and triggers
/// are dropped, recreated from `schema::SESSIONS_FTS_DDL` and repopulated.
/// No-op when the index already is `contentless_delete`.
fn migration_0046_sessions_fts_rebuild(tx: &Transaction) -> Result<(), rusqlite::Error> {
    let current: Option<String> = tx
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'sessions_fts'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if current.is_some_and(|sql| sql.contains("contentless_delete")) {
        return Ok(());
    }
    tx.execute_batch(
        "DROP TRIGGER IF EXISTS sessions_ai;
         DROP TRIGGER IF EXISTS sessions_au;
         DROP TRIGGER IF EXISTS sessions_ad;
         DROP TABLE IF EXISTS sessions_fts;",
    )?;
    tx.execute_batch(schema::SESSIONS_FTS_DDL)?;
    tx.execute_batch(
        "INSERT INTO sessions_fts(rowid, public_id, name, cwd, title)
         SELECT s.id, s.public_id, COALESCE(s.name, ''), COALESCE(s.cwd, ''),
                COALESCE((SELECT i.summary FROM intent_snapshots i
                          WHERE i.session_id = s.id ORDER BY i.id ASC LIMIT 1), '')
         FROM sessions s;",
    )
}

/// Indexes that only repeat a unique constraint or the leading columns of a
/// longer index of the same table: every write maintains them and no query
/// needs them (design D8).
const REDUNDANT_INDEXES: [&str; 12] = [
    "idx_sessions_public_id",
    "idx_tasks_public_id",
    "idx_delegations_public_id",
    "idx_messages_public_id",
    "idx_session_execution_configs_session",
    "idx_dotagents_automation_bindings_session",
    "idx_intent_session",
    "idx_llm_configs_provider_model",
    "idx_knowledge_entries_scope",
    "idx_knowledge_consolidations_scope",
    // Not in the list of design D8: found by `upgraded_schema_equals_fresh_schema`
    // (DEV-7). `idx_progress_kind` starts with the same column;
    // `UNIQUE(provider, model_id)` of `custom_models` starts with `provider`.
    "idx_progress_session",
    "idx_custom_models_provider",
];

/// Key columns of an index, in order, with their collations; `None` when a
/// column is an expression.
fn index_key(
    tx: &Transaction,
    index: &str,
) -> Result<Option<Vec<(String, String)>>, rusqlite::Error> {
    let mut stmt =
        tx.prepare("SELECT name, coll FROM pragma_index_xinfo(?1) WHERE key = 1 ORDER BY seqno")?;
    let rows = stmt.query_map([index], |row| {
        Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut key = Vec::new();
    for row in rows {
        let (name, coll) = row?;
        match name {
            Some(name) => key.push((name, coll)),
            None => return Ok(None),
        }
    }
    Ok(Some(key))
}

/// What makes `index` redundant: another index or constraint of its table
/// that starts with the same columns (and, for a unique index, is unique over
/// exactly those columns). `None` when nothing does.
fn index_cover(
    tx: &Transaction,
    table: &str,
    index: &str,
) -> Result<Option<String>, rusqlite::Error> {
    let (unique, partial): (i64, i64) = tx.query_row(
        "SELECT \"unique\", partial FROM pragma_index_list(?1) WHERE name = ?2",
        [table, index],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let Some(key) = index_key(tx, index)? else {
        return Ok(None);
    };
    if partial != 0 || key.is_empty() {
        return Ok(None);
    }
    let others: Vec<(String, i64, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT name, \"unique\", partial FROM pragma_index_list(?1) WHERE name <> ?2",
        )?;
        stmt.query_map([table, index], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<Result<_, _>>()?
    };
    for (other, other_unique, other_partial) in others {
        if other_partial != 0 {
            continue;
        }
        let Some(other_key) = index_key(tx, &other)? else {
            continue;
        };
        let covers = if unique != 0 {
            other_unique != 0 && other_key == key
        } else {
            other_key.len() >= key.len() && other_key[..key.len()] == key[..]
        };
        if covers {
            return Ok(Some(other));
        }
    }
    // A single `INTEGER PRIMARY KEY` column is the rowid, which has no index
    // entry of its own.
    if key.len() == 1 {
        let (pk, kind): (i64, String) = tx.query_row(
            "SELECT pk, type FROM pragma_table_info(?1) WHERE name = ?2",
            [table, key[0].0.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let pk_columns: i64 = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE pk > 0",
            [table],
            |row| row.get(0),
        )?;
        if pk == 1 && pk_columns == 1 && kind.eq_ignore_ascii_case("INTEGER") {
            return Ok(Some("rowid".to_string()));
        }
    }
    Ok(None)
}

/// Drops the indexes of [`REDUNDANT_INDEXES`], each after checking that its
/// cover exists (design D8). An index whose cover is missing is kept and
/// reported in the log. No-op when the indexes are absent.
fn migration_0047_drop_redundant_indexes(tx: &Transaction) -> Result<(), rusqlite::Error> {
    for index in REDUNDANT_INDEXES {
        let table: Option<String> = tx
            .query_row(
                "SELECT tbl_name FROM sqlite_master \
                 WHERE type = 'index' AND name = ?1 AND sql IS NOT NULL",
                [index],
                |row| row.get(0),
            )
            .optional()?;
        let Some(table) = table else { continue };
        match index_cover(tx, &table, index)? {
            Some(cover) => {
                log::debug!("dropping index {index} on {table}, covered by {cover}");
                tx.execute_batch(&format!("DROP INDEX \"{index}\";"))?;
            }
            None => log::warn!(
                "keeping index {index} on {table}: no unique constraint or longer index covers it"
            ),
        }
    }
    Ok(())
}

/// Record the missing terminal event of delegations that ended without one.
///
/// Until this version the status and the event were two writes, so a process
/// that exited between them left an ended delegation its parent's journal
/// still shows as running. They are one transaction now
/// (`EventJournal::append_delegation_end`), so this runs once. Skipped: a
/// delegation the journal never requested (its events were rewound), and the
/// sessions of a remote node. The rows carry no `session_seq`, so replay keeps
/// them in insert order.
fn migration_0048_missing_delegation_ends(tx: &Transaction) -> Result<(), rusqlite::Error> {
    tx.execute_batch(
        "CREATE TEMP TABLE _delegation_events AS
         SELECT e.kind = 'delegation_requested' AS requested,
                CASE WHEN e.kind = 'delegation_requested'
                     THEN json_extract(e.payload_json, '$.data.delegation.public_id')
                     ELSE json_extract(e.payload_json, '$.data.delegation_id') END AS delegation_id
         FROM event_journal e
         WHERE e.session_ref IN (
                   SELECT j.id FROM delegations d
                   JOIN sessions s ON s.id = d.session_id
                   JOIN journal_sessions j ON j.public_id = s.public_id
                   WHERE d.status IN ('complete', 'failed', 'cancelled')
                     AND s.public_id NOT IN (SELECT session_id FROM remote_session_bookmarks))
           AND e.kind IN ('delegation_requested', 'delegation_completed',
                          'delegation_failed', 'delegation_cancelled');
         CREATE INDEX temp._delegation_events_id
             ON _delegation_events(delegation_id, requested);
         INSERT INTO event_journal
             (session_ref, timestamp, origin, kind, event_id, payload_json)
         SELECT j.id, CAST(strftime('%s', 'now') AS INTEGER), 'local',
                CASE d.status WHEN 'complete' THEN 'delegation_completed'
                              WHEN 'failed' THEN 'delegation_failed'
                              ELSE 'delegation_cancelled' END,
                randomblob(16),
                CASE d.status
                    WHEN 'complete' THEN json_object('type', 'delegation_completed', 'data',
                        json_object('delegation_id', d.public_id, 'result',
                            'The delegation completed, but its summary was not recorded.'))
                    WHEN 'failed' THEN json_object('type', 'delegation_failed', 'data',
                        json_object('delegation_id', d.public_id, 'error',
                            'The delegation failed, but its reason was not recorded.'))
                    ELSE json_object('type', 'delegation_cancelled', 'data',
                        json_object('delegation_id', d.public_id, 'reason',
                            'The end of this delegation was recorded late.')) END
         FROM delegations d
         JOIN sessions s ON s.id = d.session_id
         JOIN journal_sessions j ON j.public_id = s.public_id
         WHERE d.status IN ('complete', 'failed', 'cancelled')
           AND EXISTS (SELECT 1 FROM _delegation_events x
                       WHERE x.delegation_id = d.public_id AND x.requested)
           AND NOT EXISTS (SELECT 1 FROM _delegation_events x
                           WHERE x.delegation_id = d.public_id AND NOT x.requested)
         ORDER BY d.id;
         DROP TABLE _delegation_events;",
    )
}

/// Record which delegation published each retained result, so a result
/// published by a delegation that ran by handoff is accepted on that run's
/// status. Existing rows keep NULL. Guarded so the migration is idempotent
/// for fresh installs.
fn migration_0042_workspace_result_publisher(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    schema::ensure_workspace_result_publisher(conn)
}

/// Persisted todo plan per session, for `session/list`. Existing sessions are
/// backfilled from the last `todowrite` call in their journal, through the
/// same recompute the runtime uses after a rewind. The DDL is an intentionally
/// inlined, frozen copy of `init_schema`; the schema drift test keeps the two
/// in agreement.
fn migration_0041_session_todo_plans(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_todo_plans (
            session_id INTEGER PRIMARY KEY,
            entries_json TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
        );",
    )?;
    super::todo_plan::recompute_all_todo_plans(conn)
}

fn migration_0040_peer_session_origin(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    let columns = {
        let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
        stmt.query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<HashSet<_>, _>>()?
    };
    if !columns.contains("peer_origin_json") {
        conn.execute("ALTER TABLE sessions ADD COLUMN peer_origin_json TEXT", [])?;
    }
    Ok(())
}

fn migration_0039_delegation_origin(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    let columns = {
        let mut stmt = conn.prepare("PRAGMA table_info(delegations)")?;
        stmt.query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<HashSet<_>, _>>()?
    };
    if !columns.contains("origin_json") {
        conn.execute("ALTER TABLE delegations ADD COLUMN origin_json TEXT", [])?;
    }
    Ok(())
}

/// Indexes for session message reads.
///
/// `idx_messages_session_order` returns a session's messages in history order
/// (`created_at`, then rowid) without a sort and makes the `session_id`-only
/// index redundant. `idx_message_parts_prompt` holds only prompt and steering
/// parts so prompt records are found without reading other part rows. The
/// `part_type IN (...)` predicate must stay textually identical to the one in
/// the prompt query. The DDL is an intentionally inlined, frozen copy of
/// `init_schema`; the schema drift test keeps the two in agreement.
fn migration_0037_session_message_read_indexes(
    conn: &mut Connection,
) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_messages_session_order
             ON messages(session_id, created_at);
         CREATE INDEX IF NOT EXISTS idx_message_parts_prompt
             ON message_parts(message_id, sort_order)
             WHERE part_type IN ('prompt', 'steering');
         DROP INDEX IF EXISTS idx_messages_session;",
    )
}

/// Why a bookmarked remote session exists (`delegation` for a session opened
/// by a delegation). The owning node holds the session row, so without this a
/// bookmark list cannot tell a delegated child from a user session. Existing
/// rows stay NULL, which is what they were.
fn migration_0038_remote_bookmark_fork_origin(
    conn: &mut Connection,
) -> Result<(), rusqlite::Error> {
    let existing: HashSet<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(remote_session_bookmarks)")?;
        stmt.query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<_, _>>()?
    };
    if !existing.contains("fork_origin") {
        conn.execute(
            "ALTER TABLE remote_session_bookmarks ADD COLUMN fork_origin TEXT",
            [],
        )?;
    }
    Ok(())
}

/// Mark revert frames recorded by an undo whose restore failed part-way.
///
/// Such frames are recovery points for redo, not committed undos. Existing
/// rows default to 0 (committed), which is what they were. Guarded so it is
/// idempotent for fresh installs where `init_schema` created the column.
fn migration_0036_revert_restore_failed(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    let existing: HashSet<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(revert_states)")?;
        stmt.query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<_, _>>()?
    };
    if !existing.contains("restore_failed") {
        conn.execute(
            "ALTER TABLE revert_states ADD COLUMN restore_failed INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}

/// Entity/topic junction tables used for indexed knowledge matching.
///
/// These were added to `init_schema` without a migration, so databases that
/// applied `0001_initial_reset` earlier lack them and every knowledge ingest
/// or query fails with `no such table`. The DDL is an intentionally inlined,
/// frozen copy (not shared with `init_schema`); the schema drift test keeps
/// the two in agreement.
///
/// Existing entries are backfilled from `entities_json` / `topics_json` with
/// the same normalization `ingest` uses. Only entries without any junction
/// rows are touched, so the backfill is idempotent and a no-op on fresh
/// installs. Each JSON field is parsed independently (matching `row_to_entry`):
/// a malformed field is treated as empty instead of blocking startup.
fn migration_0035_knowledge_junction_tables(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS knowledge_entry_entities (
            entry_id INTEGER NOT NULL REFERENCES knowledge_entries(id) ON DELETE CASCADE,
            entity TEXT NOT NULL,
            entity_normalized TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_kee_entry
            ON knowledge_entry_entities(entry_id);
        CREATE INDEX IF NOT EXISTS idx_kee_normalized
            ON knowledge_entry_entities(entity_normalized);

        CREATE TABLE IF NOT EXISTS knowledge_entry_topics (
            entry_id INTEGER NOT NULL REFERENCES knowledge_entries(id) ON DELETE CASCADE,
            topic TEXT NOT NULL,
            topic_normalized TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_ket_entry
            ON knowledge_entry_topics(entry_id);
        CREATE INDEX IF NOT EXISTS idx_ket_normalized
            ON knowledge_entry_topics(topic_normalized);",
    )?;

    let entries: Vec<(i64, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT id, entities_json, topics_json FROM knowledge_entries e
             WHERE NOT EXISTS (SELECT 1 FROM knowledge_entry_entities WHERE entry_id = e.id)
               AND NOT EXISTS (SELECT 1 FROM knowledge_entry_topics WHERE entry_id = e.id)",
        )?;
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_, _>>()?
    };

    for (id, entities_json, topics_json) in entries {
        let parse = |field: &str, json: &str| -> Vec<String> {
            serde_json::from_str::<Vec<String>>(json).unwrap_or_else(|err| {
                tracing::warn!(
                    entry_id = id,
                    field,
                    error = %err,
                    "malformed JSON in knowledge junction backfill; treating field as empty"
                );
                Vec::new()
            })
        };
        let entities = parse("entities_json", &entities_json);
        let topics = parse("topics_json", &topics_json);
        for entity in &entities {
            tx.execute(
                "INSERT INTO knowledge_entry_entities (entry_id, entity, entity_normalized) \
                 VALUES (?1, ?2, ?3)",
                params![
                    id,
                    entity,
                    querymt_agent_core::knowledge::text_processing::normalize_term(entity)
                ],
            )?;
        }
        for topic in &topics {
            tx.execute(
                "INSERT INTO knowledge_entry_topics (entry_id, topic, topic_normalized) \
                 VALUES (?1, ?2, ?3)",
                params![
                    id,
                    topic,
                    querymt_agent_core::knowledge::text_processing::normalize_term(topic)
                ],
            )?;
        }
    }

    tx.commit()
}

/// Per-source transferred `source_seq` ranges and the owner's history epoch
/// seen at the last sync. Older agents ignore both tables.
fn migration_0034_remote_session_coverage(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS remote_session_coverage (\
            session_id TEXT NOT NULL, \
            source_node_id TEXT NOT NULL, \
            start_seq INTEGER NOT NULL, \
            end_seq INTEGER NOT NULL, \
            PRIMARY KEY (session_id, source_node_id, start_seq)\
         );\
         CREATE TABLE IF NOT EXISTS remote_session_epoch (\
            session_id TEXT NOT NULL, \
            source_node_id TEXT NOT NULL, \
            epoch INTEGER NOT NULL, \
            PRIMARY KEY (session_id, source_node_id)\
         );",
    )
}

/// Per-session history epoch, bumped when journal events are deleted so remote
/// peers can detect rewritten history. Older agents ignore the table.
fn migration_0033_event_journal_history_epoch(
    conn: &mut Connection,
) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS event_journal_history_epoch (\
            session_id TEXT PRIMARY KEY, \
            epoch INTEGER NOT NULL DEFAULT 0\
         );",
    )
}

/// Partial index over run lifecycle rows so finding a session's unfinished
/// run reads only those rows instead of every event of the session.
///
/// The predicate must stay textually identical to the one in
/// `EventJournal::last_unfinished_run` for SQLite to use the index.
fn migration_0032_event_journal_run_lifecycle_index(
    conn: &mut Connection,
) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_event_journal_run_lifecycle \
         ON event_journal(session_id, stream_seq) \
         WHERE kind IN ('run_started', 'run_completed');",
    )
}

/// Drop the `to_session_id` cascade so deleting a successor keeps the
/// read-only marker of its previous owners.
fn migration_0031_workspace_handoff_keeps_marker(
    conn: &mut Connection,
) -> Result<(), rusqlite::Error> {
    schema::ensure_workspace_handoff_survives_successor_delete(conn)
}

/// Add `workspaces.handed_off_to` and the `workspace_handoffs` marker table.
fn migration_0030_workspace_handoff(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    schema::ensure_workspace_handoff(conn)
}

/// Add and backfill `workspaces.source_cwd` (project grouping key).
fn migration_0029_workspace_source_cwd(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    schema::ensure_workspace_source_cwd(conn)
}

/// `CREATE TABLE IF NOT EXISTS` so a database whose upgrade stopped between this
/// step and its `schema_migrations` record opens again. This is the one
/// released migration edited by `overhaul-sqlite-session-storage` (design D2,
/// approved by the user); the resulting schema is unchanged.
fn migration_0026_pending_fork_isolation(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_fork_isolation_intents (\n            session_id INTEGER PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,\n            intent_json TEXT NOT NULL\n        );",
    )
}

/// Replayable provisioning-intent columns for existing workspaces.
///
/// Adds `requested_base_ref`, `operation_id`, and `provisioning_phase` to the
/// `workspaces` table so interrupted allocation can be recovered from the
/// recorded source/policy alone instead of requiring a pre-populated
/// baseline. Existing rows keep NULLs: an absent phase is reconciled from
/// the presence of a bound baseline, and an absent requested ref only
/// matters for rows still in `provisioning`. Guarded column adds keep the
/// migration idempotent for fresh installs where `init_schema` already
/// created the columns.
fn migration_0027_workspace_provisioning_intent(
    conn: &mut Connection,
) -> Result<(), rusqlite::Error> {
    schema::ensure_workspace_provisioning_columns(conn)
}

/// Record the checkout HEAD at result-capture time on retained results.
///
/// Keeps captured HEAD distinct from live HEAD so baseline-relative review
/// stays accurate after later commits/branch movement. Existing result rows
/// keep NULL; review falls back to the workspace baseline commit. Guarded so
/// the migration is idempotent for fresh installs.
fn migration_0028_workspace_result_captured_head(
    conn: &mut Connection,
) -> Result<(), rusqlite::Error> {
    schema::ensure_workspace_result_columns(conn)
}

fn migration_0025_workspace_archival(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    let definition: String = conn.query_row(
        "SELECT sql FROM sqlite_master WHERE name = 'workspaces'",
        [],
        |row| row.get(0),
    )?;
    if definition.contains("'archived'") {
        return Ok(());
    }
    // SQLite cannot alter a CHECK constraint. Rebuild atomically with FK
    // enforcement temporarily disabled, preserving self-links and results.
    let foreign_keys: bool = conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
    let violations_before: i64 =
        conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })?;
    conn.pragma_update(None, "foreign_keys", false)?;
    let result = (|| {
        let tx = conn.transaction()?;
        let ddl = schema::workspaces_create_table_statement().replace(
            "CREATE TABLE IF NOT EXISTS workspaces",
            "CREATE TABLE workspaces_new",
        );
        tx.execute_batch(&ddl)?;

        // Copy by explicit column name, never `SELECT *`: positional copies
        // silently misalign data if the old and new column orders differ.
        // Columns the old table has but the new statement lacks (additive
        // columns added by later `ALTER TABLE` helpers) are recreated on the
        // new table first so their data survives the rebuild.
        let table_columns = |tx: &rusqlite::Transaction<'_>,
                             table: &str|
         -> Result<Vec<(String, String)>, rusqlite::Error> {
            let mut stmt = tx.prepare(&format!("PRAGMA table_info({table})"))?;
            stmt.query_map([], |row| Ok((row.get(1)?, row.get(2)?)))?
                .collect()
        };
        let old_columns = table_columns(&tx, "workspaces")?;
        let new_columns = table_columns(&tx, "workspaces_new")?;
        for (name, declared_type) in &old_columns {
            if !new_columns.iter().any(|(existing, _)| existing == name) {
                tx.execute_batch(&format!(
                    "ALTER TABLE workspaces_new ADD COLUMN \"{name}\" {declared_type}"
                ))?;
            }
        }
        let copied = old_columns
            .iter()
            .map(|(name, _)| format!("\"{name}\""))
            .collect::<Vec<_>>()
            .join(", ");
        tx.execute_batch(&format!(
            "INSERT INTO workspaces_new ({copied}) SELECT {copied} FROM workspaces; \
             DROP TABLE workspaces; \
             ALTER TABLE workspaces_new RENAME TO workspaces;"
        ))?;
        tx.execute_batch(schema::WORKSPACE_TABLES_DDL)?;
        let violations: i64 =
            tx.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })?;
        // Existing unrelated legacy FK violations must not block this
        // additive migration; the rebuild must not introduce any new ones.
        if violations != violations_before {
            return Err(rusqlite::Error::InvalidQuery);
        }
        tx.commit()
    })();
    conn.pragma_update(None, "foreign_keys", foreign_keys)?;
    result
}

/// Managed worktree workspaces and retained result provenance.
///
/// Additive migration: creates the `workspaces` and `workspace_results`
/// tables from the shared workspace DDL. Existing sessions and any other
/// rows are untouched — local sessions keep their cwd execution and gain no
/// workspace association (`owner_session_id` stays NULL until isolation is
/// requested).
fn migration_0022_worktree_workspaces(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(schema::WORKSPACE_TABLES_DDL)
}

/// Workspace provenance for undo/redo revert frames.
///
/// Records which workspace checkout a revert frame was captured against so
/// redo validates all entries before restoring (cross-workspace entries are
/// rejected without any partial restoration). Additive and nullable: frames
/// recorded before this column keep existing behavior (`workspace_root IS
/// NULL` is treated as same-workspace). The `ALTER TABLE` is guarded by a
/// column-existence check so it stays idempotent for fresh installs where
/// `init_schema` already created the column.
fn migration_0023_revert_workspace_provenance(
    conn: &mut Connection,
) -> Result<(), rusqlite::Error> {
    let existing: HashSet<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(revert_states)")?;
        stmt.query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<_, _>>()?
    };
    if !existing.contains("workspace_root") {
        conn.execute(
            "ALTER TABLE revert_states ADD COLUMN workspace_root TEXT",
            [],
        )?;
    }
    Ok(())
}

/// Requested/resolved execution isolation for delegates.
///
/// Records the delegation isolation policy (`inherit` | `shared` |
/// `isolated`) so the resolved policy survives restarts. Additive and
/// nullable: delegation rows recorded before this column inherit the
/// parent's execution mode (`isolation IS NULL` reads as `inherit`), which
/// preserves legacy shared execution for local parents. The `ALTER TABLE`
/// is guarded by a column-existence check so it stays idempotent for fresh
/// installs where `init_schema` already created the column.
fn migration_0024_delegation_isolation(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    let existing: HashSet<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(delegations)")?;
        stmt.query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<_, _>>()?
    };
    if !existing.contains("isolation") {
        conn.execute("ALTER TABLE delegations ADD COLUMN isolation TEXT", [])?;
    }
    Ok(())
}

fn migration_0021_normalize_session_cwd_slashes(
    conn: &mut Connection,
) -> Result<(), rusqlite::Error> {
    let rows: Vec<(i64, String)> = {
        let mut stmt = conn.prepare("SELECT id, cwd FROM sessions WHERE cwd IS NOT NULL")?;
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?
    };

    for (id, cwd) in rows {
        let path = Path::new(&cwd);
        if path.is_absolute() {
            let normalized: PathBuf = path.components().collect();
            let normalized = normalized.to_string_lossy().into_owned();
            if normalized != cwd {
                conn.execute(
                    "UPDATE sessions SET cwd = ?1 WHERE id = ?2",
                    params![normalized, id],
                )?;
            }
        }
    }
    Ok(())
}

fn migration_0022_session_lifecycle(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_lifecycle (
            session_id INTEGER PRIMARY KEY,
            resolved_at TEXT,
            archived_at TEXT,
            FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
        );",
    )
}

fn migration_0023_session_pins(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_pins (
            session_id INTEGER PRIMARY KEY,
            pinned_at TEXT NOT NULL,
            FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
        );",
    )
}

/// Protocol-owned automation session bindings.
///
/// One durable session per protocol scope and target profile. The binding key is
/// deterministic, so reconciling the same protocol tree across restarts reuses
/// the existing session instead of creating duplicates.
fn migration_0020_dotagents_automation_bindings(
    conn: &mut Connection,
) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS dotagents_automation_bindings (
            binding_key TEXT PRIMARY KEY,
            layer TEXT NOT NULL CHECK (layer IN ('global', 'workspace')),
            canonical_workspace TEXT,
            profile_id TEXT,
            session_public_id TEXT NOT NULL UNIQUE,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            FOREIGN KEY(session_public_id) REFERENCES sessions(public_id) ON DELETE CASCADE,
            CHECK ((layer = 'workspace' AND canonical_workspace IS NOT NULL) OR layer = 'global')
        );
        CREATE INDEX IF NOT EXISTS idx_dotagents_automation_bindings_session
            ON dotagents_automation_bindings(session_public_id);",
    )
}

/// Additive protocol-owned memory source columns.
///
/// Existing rows keep `protocol_source_key IS NULL` and are therefore treated
/// as user-created, so this migration never adopts or rewrites prior entries.
/// The partial unique index scopes the constraint to protocol-owned rows only,
/// letting the same protocol source key exist exactly once per scope.
///
/// Fresh installs already receive these columns from `init_schema`, so each
/// `ALTER TABLE` is guarded by a column-existence check to stay idempotent.
fn migration_0019_dotagents_memory_source(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    let existing: HashSet<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(knowledge_entries)")?;
        stmt.query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<_, _>>()?
    };

    for (column, definition) in [
        ("protocol_source_key", "TEXT"),
        ("protocol_fingerprint", "TEXT"),
        ("protocol_active", "INTEGER NOT NULL DEFAULT 1"),
    ] {
        if !existing.contains(column) {
            conn.execute(
                &format!("ALTER TABLE knowledge_entries ADD COLUMN {column} {definition}"),
                [],
            )?;
        }
    }

    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_knowledge_entries_protocol_source
             ON knowledge_entries(scope, protocol_source_key)
             WHERE protocol_source_key IS NOT NULL;",
    )
}

fn migration_0018_dotagents_task_state(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS dotagents_task_ownership (
            source_key TEXT PRIMARY KEY,
            task_creation_key TEXT UNIQUE NOT NULL,
            schedule_creation_key TEXT UNIQUE NOT NULL,
            layer TEXT NOT NULL CHECK (layer IN ('global', 'workspace')),
            canonical_workspace TEXT,
            task_id TEXT NOT NULL,
            fingerprint TEXT NOT NULL,
            task_public_id TEXT UNIQUE,
            schedule_public_id TEXT UNIQUE,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            FOREIGN KEY(task_public_id) REFERENCES tasks(public_id) ON DELETE SET NULL,
            FOREIGN KEY(schedule_public_id) REFERENCES schedules(public_id) ON DELETE SET NULL,
            CHECK ((layer = 'workspace' AND canonical_workspace IS NOT NULL) OR layer = 'global')
        );
        CREATE INDEX IF NOT EXISTS idx_dotagents_task_ownership_identity
            ON dotagents_task_ownership(layer, canonical_workspace, task_id);
        CREATE TABLE IF NOT EXISTS dotagents_task_approvals (
            canonical_workspace TEXT NOT NULL,
            task_id TEXT NOT NULL,
            fingerprint TEXT NOT NULL,
            decision TEXT NOT NULL CHECK (decision IN ('approve', 'deny')),
            decided_at TEXT NOT NULL,
            PRIMARY KEY(canonical_workspace, task_id, fingerprint)
        );",
    )
}

fn migration_0017_delegate_assignments(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_delegate_assignments (
            session_id INTEGER PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
            revision INTEGER NOT NULL CHECK (revision >= 0)
        );
        CREATE TABLE IF NOT EXISTS session_delegate_assignment_overrides (
            session_id INTEGER NOT NULL REFERENCES session_delegate_assignments(session_id) ON DELETE CASCADE,
            agent_id TEXT NOT NULL,
            model_id TEXT,
            provider_node_id TEXT,
            reasoning_effort TEXT,
            PRIMARY KEY (session_id, agent_id),
            CHECK (length(agent_id) > 0 AND agent_id = trim(agent_id)),
            CHECK (model_id IS NULL OR (length(model_id) > 0 AND model_id = trim(model_id))),
            CHECK (provider_node_id IS NULL OR (
                model_id IS NOT NULL AND length(provider_node_id) > 0
                AND provider_node_id = trim(provider_node_id)
            )),
            CHECK (reasoning_effort IS NULL OR reasoning_effort IN ('auto', 'low', 'medium', 'high', 'max')),
            CHECK (model_id IS NOT NULL OR reasoning_effort IS NOT NULL)
        );",
    )
}

pub(super) fn apply_migrations(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    apply_migration_list(conn, MIGRATIONS)
}

/// Applies `migrations` in order (design D2).
///
/// The busy timeout is raised to 300 s for the duration and restored to 5 s
/// afterwards, also when a step fails.
pub(super) fn apply_migration_list(
    conn: &mut Connection,
    migrations: &[Migration],
) -> Result<(), rusqlite::Error> {
    conn.busy_timeout(MIGRATION_BUSY_TIMEOUT)?;
    let result = run_migration_list(conn, migrations);
    let restored = conn.busy_timeout(DEFAULT_BUSY_TIMEOUT);
    result.and(restored)
}

fn run_migration_list(
    conn: &mut Connection,
    migrations: &[Migration],
) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        r#"
            CREATE TABLE IF NOT EXISTS schema_migrations (
                version TEXT PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );
        "#,
    )?;

    // A current database takes no lock, so opening it never waits for
    // another process.
    let recorded: HashSet<String> = conn
        .prepare("SELECT version FROM schema_migrations")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    if migrations.iter().all(|m| recorded.contains(m.version)) {
        return Ok(());
    }
    // Held from the first check to the last record: legacy steps manage their
    // own transactions and pragmas, so SQLite's write lock cannot cover a
    // step from its check to its record.
    let _upgrade = UpgradeLock::acquire(conn)?;

    for migration in migrations {
        match migration.apply {
            MigrationFn::Atomic(apply) => {
                // A recorded step stays recorded: skip it without taking the
                // write lock, so opening a current database never waits for
                // another process's writes.
                if is_applied(conn, migration.version)? {
                    continue;
                }
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                // Re-read inside the write lock: the loser of a race sees the
                // step as done.
                if is_applied(&tx, migration.version)? {
                    continue;
                }
                apply(&tx)?;
                record_migration(&tx, migration.version)?;
                tx.commit()?;
            }
            MigrationFn::Legacy(apply) => {
                // Re-read before each step to narrow the race with another
                // process that is upgrading the same file.
                if is_applied(conn, migration.version)? {
                    continue;
                }
                if let Err(err) = apply(conn) {
                    // A step that raced with another process can fail on the
                    // objects the winner just created. If the winner has
                    // recorded it, the step is done.
                    if is_applied(conn, migration.version).unwrap_or(false) {
                        continue;
                    }
                    return Err(err);
                }
                record_migration(conn, migration.version)?;
            }
        }
    }

    Ok(())
}

/// Exclusive lock on `<database>.upgrade-lock`, held while migrations run so
/// two processes never interleave upgrade steps of one database file. Not
/// taken for in-memory databases. The file is left in place: removing it
/// would let a waiter lock an unlinked file while a newcomer locks a new one.
struct UpgradeLock {
    _file: Option<std::fs::File>,
}

impl UpgradeLock {
    const POLL: Duration = Duration::from_millis(50);

    fn acquire(conn: &Connection) -> Result<Self, rusqlite::Error> {
        let Some(db_path) = conn.path().filter(|path| !path.is_empty()) else {
            return Ok(Self { _file: None });
        };
        let lock_path = format!("{db_path}.upgrade-lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|err| upgrade_lock_error(&lock_path, &err.to_string()))?;
        let started = std::time::Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: Some(file) }),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if started.elapsed() >= MIGRATION_BUSY_TIMEOUT {
                        return Err(rusqlite::Error::SqliteFailure(
                            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                            Some(format!(
                                "another process is upgrading the session database \
                                 (lock {lock_path} held for {:?})",
                                MIGRATION_BUSY_TIMEOUT
                            )),
                        ));
                    }
                    std::thread::sleep(Self::POLL);
                }
                Err(std::fs::TryLockError::Error(err)) => {
                    return Err(upgrade_lock_error(&lock_path, &err.to_string()));
                }
            }
        }
    }
}

fn upgrade_lock_error(lock_path: &str, cause: &str) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
        Some(format!("cannot lock {lock_path} for the upgrade: {cause}")),
    )
}

/// The step from which the journal readers' schema (`journal_sessions`,
/// `session_ref`) exists.
const JOURNAL_REKEY_VERSION: &str = "0044_event_journal_rekey";

/// For a database opened without migrations: fails when it holds a journal
/// from before [`JOURNAL_REKEY_VERSION`], which the readers cannot read. A
/// file without a journal (new or empty) passes.
pub(super) fn require_rekeyed_journal(conn: &Connection) -> Result<(), rusqlite::Error> {
    let table_exists = |name: &str| -> Result<bool, rusqlite::Error> {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |row| row.get(0),
        )
    };
    if !table_exists("event_journal")? {
        return Ok(());
    }
    if table_exists("schema_migrations")? && is_applied(conn, JOURNAL_REKEY_VERSION)? {
        return Ok(());
    }
    Err(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
        Some(format!(
            "the session database predates migration {JOURNAL_REKEY_VERSION} and cannot be \
             read without migrating; open a copy of it with migrations"
        )),
    ))
}

fn is_applied(conn: &Connection, version: &str) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = ?1)",
        [version],
        |row| row.get(0),
    )
}

fn record_migration(conn: &Connection, version: &str) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
        params![version, OffsetDateTime::now_utc().unix_timestamp()],
    )?;
    Ok(())
}

fn migration_0016_remote_sync_progress(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS remote_session_sync (
            session_id TEXT NOT NULL,
            source_node_id TEXT NOT NULL,
            source_seq INTEGER NOT NULL DEFAULT 0,
            complete INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (session_id, source_node_id)
        );",
    )
}

fn migration_0001_initial_reset(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    // Migration 0001 intentionally resets all known tables so this release becomes
    // the new baseline for forward-only schema evolution.
    conn.execute_batch(
        r#"
            DROP TABLE IF EXISTS message_tool_calls;
            DROP TABLE IF EXISTS message_binaries;
            DROP TABLE IF EXISTS message_usage;
            DROP TABLE IF EXISTS messages_fts;
            DROP TABLE IF EXISTS message_parts;
            DROP TABLE IF EXISTS messages;
            DROP TABLE IF EXISTS events;
            DROP TABLE IF EXISTS event_journal_seq;
            DROP TABLE IF EXISTS event_journal;
            DROP TABLE IF EXISTS llm_configs;
            DROP TABLE IF EXISTS custom_models;
            DROP TABLE IF EXISTS revert_states;
            DROP TABLE IF EXISTS delegations;
            DROP TABLE IF EXISTS artifacts;
            DROP TABLE IF EXISTS progress_entries;
            DROP TABLE IF EXISTS alternatives;
            DROP TABLE IF EXISTS decisions;
            DROP TABLE IF EXISTS intent_snapshots;
            DROP TABLE IF EXISTS tasks;
            DROP TABLE IF EXISTS sessions;
            DROP TABLE IF EXISTS session_execution_configs;
            DROP TABLE IF EXISTS llm_configs;
        "#,
    )?;

    schema::init_schema(conn)?;
    Ok(())
}

fn migration_0002_drop_legacy_events(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    // The legacy `events` table is no longer used. All event reads and writes
    // go through the `event_journal` table exclusively.
    conn.execute_batch(
        r#"
            DROP TABLE IF EXISTS events;
        "#,
    )?;
    Ok(())
}

fn migration_0003_message_source_model(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    // Preserve assistant-origin provider/model metadata for cross-model replay logic.
    let mut stmt = conn.prepare("PRAGMA table_info(messages)")?;
    let columns = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<HashSet<_>, _>>()?;

    if !columns.contains("source_provider") {
        conn.execute("ALTER TABLE messages ADD COLUMN source_provider TEXT", [])?;
    }
    if !columns.contains("source_model") {
        conn.execute("ALTER TABLE messages ADD COLUMN source_model TEXT", [])?;
    }

    Ok(())
}

fn migration_0004_add_session_kind(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    // Add optional session kind metadata (e.g. "recurring") for UI labeling.
    let has_session_kind = {
        let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
        let columns = stmt.query_map([], |row| row.get::<_, String>(1))?;
        columns
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .any(|name| name == "session_kind")
    };

    if !has_session_kind {
        conn.execute("ALTER TABLE sessions ADD COLUMN session_kind TEXT", [])?;
    }

    Ok(())
}

// FROZEN: reflects the schema as of March 2026. Later knowledge schema lives in
// its own migrations (protocol columns in 0019, entity/topic junction tables in
// 0035). Do not extend this one; add a new migration instead.
fn migration_0005_add_scheduler_and_knowledge_tables(
    conn: &mut Connection,
) -> Result<(), rusqlite::Error> {
    // Add tables introduced after the 0001 baseline that existing databases may
    // be missing. All statements use IF NOT EXISTS / IF NOT EXISTS so this is
    // safe to run against fresh installs where init_schema already created them.
    conn.execute_batch(
        r#"
            CREATE TABLE IF NOT EXISTS schedules (
                id INTEGER PRIMARY KEY,
                public_id TEXT UNIQUE NOT NULL,
                task_id INTEGER NOT NULL,
                task_public_id TEXT NOT NULL,
                session_id INTEGER NOT NULL,
                session_public_id TEXT NOT NULL,
                trigger_json TEXT NOT NULL,
                state TEXT NOT NULL DEFAULT 'armed',
                last_run_at TEXT,
                next_run_at TEXT,
                run_count INTEGER NOT NULL DEFAULT 0,
                consecutive_failures INTEGER NOT NULL DEFAULT 0,
                config_json TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                FOREIGN KEY(task_id) REFERENCES tasks(id) ON DELETE CASCADE,
                FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_schedules_state_next_run
                ON schedules(state, next_run_at) WHERE state = 'armed';
            CREATE INDEX IF NOT EXISTS idx_schedules_running_last_run
                ON schedules(last_run_at) WHERE state = 'running';
            CREATE INDEX IF NOT EXISTS idx_schedules_terminal_updated
                ON schedules(state, updated_at) WHERE state IN ('failed', 'exhausted');
            CREATE INDEX IF NOT EXISTS idx_schedules_session_public
                ON schedules(session_public_id);
            CREATE INDEX IF NOT EXISTS idx_schedules_task_public
                ON schedules(task_public_id);

            CREATE TABLE IF NOT EXISTS scheduler_lease (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                owner_id TEXT NOT NULL,
                acquired_at TEXT NOT NULL,
                expires_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS knowledge_entries (
                id INTEGER PRIMARY KEY,
                public_id TEXT UNIQUE NOT NULL,
                scope TEXT NOT NULL,
                source TEXT NOT NULL,
                raw_text TEXT,
                summary TEXT NOT NULL,
                entities_json TEXT NOT NULL DEFAULT '[]',
                topics_json TEXT NOT NULL DEFAULT '[]',
                connections_json TEXT NOT NULL DEFAULT '[]',
                importance REAL NOT NULL DEFAULT 0.5,
                consolidated_at TEXT,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_knowledge_entries_scope
                ON knowledge_entries(scope);
            CREATE INDEX IF NOT EXISTS idx_knowledge_entries_unconsolidated
                ON knowledge_entries(scope, consolidated_at)
                WHERE consolidated_at IS NULL;
            CREATE INDEX IF NOT EXISTS idx_knowledge_entries_created
                ON knowledge_entries(scope, created_at);

            CREATE TABLE IF NOT EXISTS knowledge_consolidations (
                id INTEGER PRIMARY KEY,
                public_id TEXT UNIQUE NOT NULL,
                scope TEXT NOT NULL,
                source_entry_public_ids_json TEXT NOT NULL,
                summary TEXT NOT NULL,
                insight TEXT NOT NULL,
                connections_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_knowledge_consolidations_scope
                ON knowledge_consolidations(scope);
            CREATE INDEX IF NOT EXISTS idx_knowledge_consolidations_created
                ON knowledge_consolidations(scope, created_at);

            CREATE TABLE IF NOT EXISTS knowledge_ingestion_log (
                id INTEGER PRIMARY KEY,
                scope TEXT NOT NULL,
                source_key TEXT NOT NULL,
                processed_at TEXT NOT NULL,
                UNIQUE(scope, source_key)
            );
        "#,
    )?;
    Ok(())
}

fn migration_0007_intent_session_id_index(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    // Add composite index on intent_snapshots(session_id, id) so the correlated
    // MIN(id) subquery in get_session_list_view resolves in O(1) per session
    // instead of scanning all intents for that session.
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_intent_session_id ON intent_snapshots(session_id, id);",
    )
}

// FROZEN: historical snapshot, see `migration_0005_add_scheduler_and_knowledge_tables`.
fn migration_0006_add_knowledge_fts5(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    // Add FTS5 full-text search indexes for the knowledge layer.
    // Uses external-content tables backed by the base knowledge tables,
    // with porter-stemming unicode61 tokenizer for English stemming.
    conn.execute_batch(
        r#"
            -- FTS5 virtual tables (external content, porter stemming)
            CREATE VIRTUAL TABLE IF NOT EXISTS knowledge_entries_fts USING fts5(
                summary, raw_text, source,
                content='knowledge_entries',
                content_rowid='id',
                tokenize='porter unicode61'
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS knowledge_consolidations_fts USING fts5(
                summary, insight,
                content='knowledge_consolidations',
                content_rowid='id',
                tokenize='porter unicode61'
            );

            -- Sync triggers for knowledge_entries
            CREATE TRIGGER IF NOT EXISTS knowledge_entries_ai AFTER INSERT ON knowledge_entries BEGIN
                INSERT INTO knowledge_entries_fts(rowid, summary, raw_text, source)
                VALUES (new.id, new.summary, COALESCE(new.raw_text, ''), new.source);
            END;

            CREATE TRIGGER IF NOT EXISTS knowledge_entries_au AFTER UPDATE ON knowledge_entries BEGIN
                INSERT INTO knowledge_entries_fts(knowledge_entries_fts, rowid, summary, raw_text, source)
                VALUES ('delete', old.id, old.summary, COALESCE(old.raw_text, ''), old.source);
                INSERT INTO knowledge_entries_fts(rowid, summary, raw_text, source)
                VALUES (new.id, new.summary, COALESCE(new.raw_text, ''), new.source);
            END;

            CREATE TRIGGER IF NOT EXISTS knowledge_entries_ad AFTER DELETE ON knowledge_entries BEGIN
                INSERT INTO knowledge_entries_fts(knowledge_entries_fts, rowid, summary, raw_text, source)
                VALUES ('delete', old.id, old.summary, COALESCE(old.raw_text, ''), old.source);
            END;

            -- Sync triggers for knowledge_consolidations
            CREATE TRIGGER IF NOT EXISTS knowledge_consolidations_ai AFTER INSERT ON knowledge_consolidations BEGIN
                INSERT INTO knowledge_consolidations_fts(rowid, summary, insight)
                VALUES (new.id, new.summary, new.insight);
            END;

            CREATE TRIGGER IF NOT EXISTS knowledge_consolidations_au AFTER UPDATE ON knowledge_consolidations BEGIN
                INSERT INTO knowledge_consolidations_fts(knowledge_consolidations_fts, rowid, summary, insight)
                VALUES ('delete', old.id, old.summary, old.insight);
                INSERT INTO knowledge_consolidations_fts(rowid, summary, insight)
                VALUES (new.id, new.summary, new.insight);
            END;

            CREATE TRIGGER IF NOT EXISTS knowledge_consolidations_ad AFTER DELETE ON knowledge_consolidations BEGIN
                INSERT INTO knowledge_consolidations_fts(knowledge_consolidations_fts, rowid, summary, insight)
                VALUES ('delete', old.id, old.summary, old.insight);
            END;
        "#,
    )?;

    // Rebuild FTS indexes from any existing data in the base tables.
    // This is a no-op on fresh installs but populates the index for
    // databases that already had knowledge entries before this migration.
    conn.execute_batch(
        r#"
            INSERT INTO knowledge_entries_fts(knowledge_entries_fts) VALUES('rebuild');
            INSERT INTO knowledge_consolidations_fts(knowledge_consolidations_fts) VALUES('rebuild');
        "#,
    )?;

    Ok(())
}

fn migration_0008_remote_session_bookmarks(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        r#"
            CREATE TABLE IF NOT EXISTS remote_session_bookmarks (
                session_id TEXT PRIMARY KEY,
                node_id    TEXT NOT NULL,
                peer_label TEXT NOT NULL,
                cwd        TEXT,
                created_at INTEGER NOT NULL DEFAULT 0,
                title      TEXT
            );
        "#,
    )?;
    Ok(())
}

fn migration_0009_sessions_browse_and_search_indexes(
    conn: &mut Connection,
) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        r#"
            CREATE INDEX IF NOT EXISTS idx_sessions_cwd_updated ON sessions(cwd, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions(updated_at DESC);

            DROP TRIGGER IF EXISTS sessions_ai;
            DROP TRIGGER IF EXISTS sessions_au;
            DROP TRIGGER IF EXISTS sessions_ad;
            DROP TABLE IF EXISTS sessions_fts;

            CREATE VIRTUAL TABLE sessions_fts USING fts5(
                public_id,
                name,
                cwd,
                title,
                content='',
                tokenize='porter unicode61'
            );

            CREATE TRIGGER sessions_ai AFTER INSERT ON sessions BEGIN
                INSERT INTO sessions_fts(rowid, public_id, name, cwd, title)
                VALUES (
                    new.id,
                    new.public_id,
                    COALESCE(new.name, ''),
                    COALESCE(new.cwd, ''),
                    COALESCE((SELECT i.summary FROM intent_snapshots i WHERE i.session_id = new.id ORDER BY i.id ASC LIMIT 1), '')
                );
            END;

            CREATE TRIGGER sessions_au AFTER UPDATE ON sessions BEGIN
                INSERT INTO sessions_fts(sessions_fts, rowid) VALUES ('delete', old.id);
                INSERT INTO sessions_fts(rowid, public_id, name, cwd, title)
                VALUES (
                    new.id, new.public_id, COALESCE(new.name, ''), COALESCE(new.cwd, ''),
                    COALESCE((SELECT i.summary FROM intent_snapshots i WHERE i.session_id = new.id ORDER BY i.id ASC LIMIT 1), '')
                );
            END;

            CREATE TRIGGER sessions_ad AFTER DELETE ON sessions BEGIN
                INSERT INTO sessions_fts(sessions_fts, rowid) VALUES ('delete', old.id);
            END;

            INSERT INTO sessions_fts(rowid, public_id, name, cwd, title)
            SELECT s.id, s.public_id, COALESCE(s.name, ''), COALESCE(s.cwd, ''),
                   COALESCE((SELECT i.summary FROM intent_snapshots i
                             WHERE i.session_id = s.id ORDER BY i.id ASC LIMIT 1), '')
            FROM sessions s;
        "#,
    )?;

    Ok(())
}

fn migration_0010_profile_bindings(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        r#"
            CREATE TABLE IF NOT EXISTS profile_bindings (
                session_id TEXT PRIMARY KEY,
                profile_id TEXT NOT NULL
            );
        "#,
    )?;
    Ok(())
}

fn migration_0011_session_runtime_bindings(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    match conn.execute("ALTER TABLE profile_bindings ADD COLUMN agent_id TEXT", []) {
        Ok(_) => Ok(()),
        Err(error) if error.to_string().contains("duplicate column name") => Ok(()),
        Err(error) => Err(error),
    }
}

fn migration_0013_session_provider_locks(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    for statement in [
        "ALTER TABLE profile_bindings ADD COLUMN profile_fingerprint TEXT",
        "ALTER TABLE profile_bindings ADD COLUMN provider_lock_digest TEXT",
        "ALTER TABLE profile_bindings ADD COLUMN provider_locks_json TEXT",
    ] {
        match conn.execute(statement, []) {
            Ok(_) => {}
            Err(error) if error.to_string().contains("duplicate column name") => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn migration_0014_session_control(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        r#"
            CREATE TABLE IF NOT EXISTS session_control_states (
                session_id INTEGER PRIMARY KEY,
                active_mode TEXT NOT NULL,
                reasoning_effort TEXT,
                revision INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS session_mode_model_bindings (
                session_id INTEGER NOT NULL,
                mode TEXT NOT NULL,
                model_id TEXT NOT NULL,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                llm_config_id INTEGER NOT NULL,
                provider_node_id TEXT,
                PRIMARY KEY(session_id, mode),
                FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE,
                FOREIGN KEY(llm_config_id) REFERENCES llm_configs(id) ON DELETE RESTRICT
            );
        "#,
    )
}

/// Remote event source identity (plan §15).
///
/// Adds the source-side cursor to the event journal so relayed durable events
/// can be deduplicated and backfilled exactly once after reconnect:
/// - `source_node_id`: stable remote node identity (bookmark `node_id`);
///   `source_node` remains display metadata only.
/// - `source_seq`: the host journal's stream sequence for the event.
///
/// Uniqueness is enforced with a partial index so local rows (no source
/// identity) are unaffected and pre-migration rows remain valid. Additive
/// migration: existing journals/bookmarks are preserved.
///
/// Concurrent connect paths (e.g. several runtimes opening one database
/// file) can execute this migration simultaneously: the check-and-alter runs
/// inside an immediate transaction so a racing second runner observes the
/// committed columns and skips the ALTER instead of failing with
/// "duplicate column name".
fn migration_0015_event_source_identity(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let has_column = |name: &str| -> Result<bool, rusqlite::Error> {
        tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('event_journal') WHERE name = ?1)",
            params![name],
            |row| row.get::<_, i64>(0),
        )
        .map(|exists| exists != 0)
    };
    if !has_column("source_node_id")? {
        tx.execute_batch("ALTER TABLE event_journal ADD COLUMN source_node_id TEXT;")?;
    }
    if !has_column("source_seq")? {
        tx.execute_batch("ALTER TABLE event_journal ADD COLUMN source_seq INTEGER;")?;
    }
    tx.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_event_journal_source_identity \
         ON event_journal(session_id, source_node_id, source_seq) \
         WHERE source_node_id IS NOT NULL AND source_seq IS NOT NULL;",
    )?;
    tx.commit()
}

/// Producer-assigned per-session event sequence (`ordered-session-events`).
///
/// Adds `event_journal.session_seq` with a unique index on
/// `(session_id, session_seq)` (local rows only, see below) and backfills
/// locally produced legacy rows from
/// their `stream_seq` order (1..n per session). Relayed legacy rows
/// (`source_node_id` set or remote origin) stay `NULL`: the host's per-session
/// numbering is unknown for them, and numbering them locally could collide
/// with the host values later relayed events carry. Replay orders by
/// `session_seq` and falls back to `stream_seq`, so legacy order is unchanged.
///
/// Downgrade note: an older binary ignores the column but assigns journal order
/// itself, so restore a pre-migration backup to roll back.
fn migration_0024_event_journal_session_seq(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let has_column: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('event_journal') WHERE name = 'session_seq')",
        [],
        |row| row.get::<_, i64>(0),
    )? != 0;
    if !has_column {
        tx.execute_batch("ALTER TABLE event_journal ADD COLUMN session_seq INTEGER;")?;
    }
    tx.execute_batch(
        "UPDATE event_journal SET session_seq = (
             SELECT n FROM (
                 SELECT event_id AS id,
                        ROW_NUMBER() OVER (PARTITION BY session_id ORDER BY stream_seq) AS n
                 FROM event_journal
                 WHERE source_node_id IS NULL AND origin != 'remote'
             ) AS numbered
             WHERE numbered.id = event_journal.event_id
         )
         WHERE session_seq IS NULL AND source_node_id IS NULL AND origin != 'remote';
         -- Uniqueness covers this node's own numbering only. Relayed rows keep
         -- the host's numbers (a separate sequence, deduplicated by source
         -- identity), so they must not collide with local ones.
         DROP INDEX IF EXISTS idx_event_journal_session_order;
         CREATE UNIQUE INDEX idx_event_journal_session_order
             ON event_journal(session_id, session_seq)
             WHERE session_seq IS NOT NULL AND source_node_id IS NULL;",
    )?;
    tx.commit()
}

fn migration_0012_task_and_intent_revisions(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.transaction()?;
    for statement in [
        "ALTER TABLE tasks ADD COLUMN revision INTEGER NOT NULL DEFAULT 1",
        "ALTER TABLE tasks ADD COLUMN creation_key TEXT",
        "ALTER TABLE tasks ADD COLUMN completion_evidence TEXT",
        "ALTER TABLE tasks ADD COLUMN completed_at TEXT",
        "ALTER TABLE intent_snapshots ADD COLUMN revision INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE intent_snapshots ADD COLUMN source TEXT NOT NULL DEFAULT 'legacy'",
        "ALTER TABLE intent_snapshots ADD COLUMN source_ref TEXT",
    ] {
        match tx.execute(statement, []) {
            Ok(_) => {}
            Err(error) if error.to_string().contains("duplicate column name") => {}
            Err(error) => return Err(error),
        }
    }
    tx.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_tasks_session_creation_key
         ON tasks(session_id, creation_key) WHERE creation_key IS NOT NULL;",
    )?;
    tx.commit()
}
