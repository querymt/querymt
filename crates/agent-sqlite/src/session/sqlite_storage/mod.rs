//! SQLite-backed storage for agent sessions.
//!
//! This module is split into focused submodules:
//!
//! | File               | Responsibility                                      |
//! |--------------------|-----------------------------------------------------|
//! | `mod.rs`           | `SqliteStorage` struct, connection helpers          |
//! | `session_store.rs` | `impl SessionStore` — messages, LLM cfg, undo, ...  |
//! | `view_store.rs`    | `impl ViewStore` — projections, session list        |
//! | `event_journal.rs` | `impl EventJournal` — durable event persistence    |
//! | `migrations.rs`    | Schema migrations (0001 … 0007)                     |
//! | `row_parsers.rs`   | Shared SQLite row → domain-type helpers             |
//! | `tests.rs`         | Integration tests                                   |

pub(crate) mod blocking;
mod content_store;
mod event_journal;
mod maintenance;
mod migrations;
mod row_parsers;
mod session_store;
mod todo_plan;
mod view_store;

#[cfg(test)]
mod tests;

use crate::error::session_db_error;
use parking_lot::Mutex;
use rusqlite::Connection;
use std::path::PathBuf;
use std::sync::Arc;

use querymt_agent_core::session::error::{SessionError, SessionResult};

pub use content_store::ContentStats;
pub use maintenance::MaintenanceState;
use migrations::apply_migrations;

/// Switch file databases to WAL with `synchronous=NORMAL`.
///
/// The ordered per-session event writer batches durable events, and the
/// `event_emit` benchmark showed streaming latency stays within its threshold
/// only when commits do not each pay a full fsync (see the `ordered-session-events`
/// design). `synchronous=NORMAL` in WAL mode may lose the most recent commits
/// on power loss but cannot corrupt the database. In-memory databases are left
/// unchanged. A failure to enable WAL (for example on a filesystem without
/// shared-memory support) is logged and the default journal mode is kept.
fn configure_journal_durability(
    conn: &Connection,
    path: &std::path::Path,
) -> Result<(), rusqlite::Error> {
    if path.as_os_str() == ":memory:" || path.as_os_str().is_empty() {
        return Ok(());
    }
    // Once the log is checkpointed it is cut back to this size, so a large
    // write does not leave a log of that size behind.
    conn.execute_batch(&format!(
        "PRAGMA journal_size_limit = {WAL_SIZE_LIMIT_BYTES};"
    ))?;
    match conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0)) {
        Ok(mode) if mode.eq_ignore_ascii_case("wal") => {
            conn.execute_batch("PRAGMA synchronous=NORMAL;")?;
        }
        Ok(mode) => {
            log::warn!("SQLite journal_mode stayed '{mode}'; keeping default durability settings");
        }
        Err(err) => {
            log::warn!("failed to enable SQLite WAL mode: {err}; keeping default settings");
        }
    }
    Ok(())
}

/// Limit of the write-ahead log file after a checkpoint (64 MiB).
const WAL_SIZE_LIMIT_BYTES: i64 = 67_108_864;

/// Prepared statements kept per connection (rusqlite's default is 16).
const STATEMENT_CACHE_CAPACITY: usize = 64;

/// 64 MiB page cache (negative = KiB) and up to 256 MiB memory-mapped reads.
const SESSION_DB_CACHE_KIB: i64 = 65_536;
const SESSION_DB_MMAP_BYTES: i64 = 268_435_456;

/// Enlarge the page cache and enable memory-mapped reads for file databases,
/// so cold session reads do not go to disk page by page. In-memory databases
/// are left unchanged. `mmap_size` is capped silently by the SQLite build; if
/// mmap is unavailable it stays 0 and SQLite uses normal reads.
fn configure_read_cache(conn: &Connection, path: &std::path::Path) -> Result<(), rusqlite::Error> {
    if path.as_os_str() == ":memory:" || path.as_os_str().is_empty() {
        return Ok(());
    }
    conn.execute_batch(&format!(
        "PRAGMA cache_size = -{SESSION_DB_CACHE_KIB};\nPRAGMA mmap_size = {SESSION_DB_MMAP_BYTES};"
    ))
}

/// Bring a bare connection to the current schema (`init_schema` plus every
/// migration). Tests and test helpers that open raw connections use this
/// instead of `init_schema`, which stops at the `0001` baseline.
#[cfg(any(test, feature = "test-support"))]
pub fn migrate_for_test(conn: &mut Connection) -> Result<(), rusqlite::Error> {
    apply_migrations(conn)
}

/// Remove this node's journal copy and the per-session rows of a session id
/// (design D5): the journal (its events, and through them their content links,
/// cascade from `journal_sessions`), history epoch, remote sync progress,
/// coverage and epoch, and the profile binding. The caller runs it inside the
/// transaction that removes the session or the bookmark. Returns whether any
/// row was removed.
pub(crate) fn remove_session_journal_state(
    conn: &Connection,
    public_id: &str,
) -> Result<bool, rusqlite::Error> {
    let mut removed = 0;
    for sql in [
        "DELETE FROM journal_sessions WHERE public_id = ?1",
        "DELETE FROM event_journal_history_epoch WHERE session_id = ?1",
        "DELETE FROM remote_session_sync WHERE session_id = ?1",
        "DELETE FROM remote_session_coverage WHERE session_id = ?1",
        "DELETE FROM remote_session_epoch WHERE session_id = ?1",
        "DELETE FROM profile_bindings WHERE session_id = ?1",
    ] {
        removed += conn.execute(sql, [public_id])?;
    }
    Ok(removed > 0)
}

/// A unified SQLite storage implementation.
///
/// This implementation provides all storage functionality in a single struct:
/// - Session and message persistence (SessionStore)
/// - Durable event persistence and querying (EventJournal)
/// - View generation for observability (ViewStore)
/// - Storage backend interface (StorageBackend)
///
/// ## Session Isolation Guarantees
///
/// This implementation ensures strict session isolation through:
/// 1. **Unique Session IDs**: Each session has a UUID-based unique identifier
/// 2. **Query Scoping**: All database queries are scoped by session_id
/// 3. **Thread-Safe Access**: Uses `Arc<Mutex<Connection>>` for thread-safe database access
/// 4. **Non-Blocking Operations**: All database operations use `spawn_blocking` to avoid
///    blocking the async runtime, allowing parallel session operations
///
/// ## Concurrency Model
///
/// - The `Mutex<Connection>` serializes database access but only for the duration of each query
/// - Each operation quickly acquires the lock, executes the query, and releases the lock
/// - Different sessions can execute operations in parallel (interleaved database access)
/// - Within a session, operations are executed in the order they arrive
///
/// This design balances simplicity (single connection) with reasonable concurrency
/// for most use cases. For higher throughput, consider using a connection pool.
#[derive(Clone)]
pub struct SqliteStorage {
    pub(super) conn: Arc<Mutex<Connection>>,
    /// Directory of per-session run leases; `None` for in-memory databases.
    run_lease_root: Option<PathBuf>,
    /// Background maintenance (design D7); the last clone to drop stops it.
    maintenance: Arc<maintenance::Guard>,
}

impl SqliteStorage {
    /// Expose the raw connection for sharing with other SQLite-backed components
    /// (e.g. `SqliteScheduleRepository`, `SqliteKnowledgeStore`) that operate
    /// on the same database.
    pub fn conn(&self) -> Arc<Mutex<Connection>> {
        self.conn.clone()
    }

    /// Expose the raw connection for test assertions (e.g. querying legacy tables).
    #[cfg(any(test, feature = "test-support"))]
    pub fn conn_for_test(&self) -> Arc<Mutex<Connection>> {
        self.conn.clone()
    }

    /// Directory holding this database's per-session run leases.
    pub fn run_lease_root(&self) -> Option<PathBuf> {
        self.run_lease_root.clone()
    }

    /// Override the run lease root (tests opt in with a temp directory).
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_run_lease_root(mut self, root: PathBuf) -> Self {
        self.run_lease_root = Some(root);
        self
    }

    pub async fn connect(path: PathBuf) -> SessionResult<Self> {
        Self::connect_with_options(path, true).await
    }

    /// Connect to the database with control over migration behavior.
    ///
    /// When `migrate` is `false`, the database is opened as-is without running
    /// migrations.  This is useful for read-only tooling (e.g. session replay,
    /// export) that must not alter the existing data.
    pub async fn connect_with_options(path: PathBuf, migrate: bool) -> SessionResult<Self> {
        Self::open(path, migrate, migrate).await
    }

    /// Opens an existing file database read-only (`SQLITE_OPEN_READ_ONLY`
    /// and `query_only`), without migrations or the maintenance task, for
    /// reporting tools. Like `connect_with_options(path, false)`, a database
    /// whose journal is not re-keyed is refused.
    pub async fn open_read_only(path: PathBuf) -> SessionResult<Self> {
        let run_lease_root = querymt_agent_core::run_lease_path::run_lease_root_for_db(&path);
        let conn = tokio::task::spawn_blocking(move || -> Result<Connection, rusqlite::Error> {
            let conn = Connection::open_with_flags(
                &path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE_CAPACITY);
            conn.execute_batch("PRAGMA query_only = ON;")?;
            configure_read_cache(&conn, &path)?;
            migrations::require_rekeyed_journal(&conn)?;
            Ok(conn)
        })
        .await
        .map_err(|e| SessionError::Other(format!("Failed to spawn blocking task: {}", e)))?
        .map_err(session_db_error)?;
        let shared = maintenance::Shared::new();
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            run_lease_root,
            maintenance: Arc::new(maintenance::Guard::new(shared)),
        })
    }

    /// Opens a file database with migrations but without the background
    /// maintenance task, so a test controls every conversion step itself.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn connect_without_maintenance_task(path: PathBuf) -> SessionResult<Self> {
        Self::open(path, true, false).await
    }

    async fn open(path: PathBuf, migrate: bool, background: bool) -> SessionResult<Self> {
        let in_memory = path.as_os_str() == ":memory:" || path.as_os_str().is_empty();
        let db_path = path.clone();
        let run_lease_root = querymt_agent_core::run_lease_path::run_lease_root_for_db(&path);
        let conn = tokio::task::spawn_blocking(move || -> Result<Connection, rusqlite::Error> {
            let mut conn = Connection::open(&db_path)?;
            conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE_CAPACITY);
            conn.execute("PRAGMA foreign_keys = ON;", [])?;
            configure_read_cache(&conn, &db_path)?;
            if migrate {
                if !in_memory {
                    // Takes effect only on a file without tables: a new
                    // database starts in incremental mode, an existing one
                    // adopts it through the VACUUM below.
                    conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")?;
                }
                configure_journal_durability(&conn, &db_path)?;
                let migrating = std::time::Instant::now();
                apply_migrations(&mut conn)?;
                if !in_memory {
                    log::info!(
                        "migrations of {} took {:?}",
                        db_path.display(),
                        migrating.elapsed()
                    );
                    maintenance::adopt_incremental_vacuum(&conn, &db_path);
                }
            } else {
                // The readers need the re-keyed journal; an older database
                // is refused here instead of failing on its first read.
                migrations::require_rekeyed_journal(&conn)?;
            }
            Ok(conn)
        })
        .await
        .map_err(|e| SessionError::Other(format!("Failed to spawn blocking task: {}", e)))?
        .map_err(session_db_error)?;

        let conn = Arc::new(Mutex::new(conn));
        let shared = maintenance::Shared::new();
        let guard = maintenance::Guard::new(shared.clone());
        if migrate && background && !in_memory {
            guard.set_task(maintenance::spawn(Arc::downgrade(&conn), shared));
        }
        Ok(Self {
            conn,
            run_lease_root,
            maintenance: Arc::new(guard),
        })
    }

    /// Runs one bounded unit of maintenance (design D7): a batch of content
    /// conversion, else an incremental vacuum step.
    pub async fn maintenance_step(&self) -> SessionResult<MaintenanceState> {
        let shared = self.maintenance.shared.clone();
        self.run_blocking(move |conn| maintenance::step(conn, &shared))
            .await
    }

    /// Calls [`Self::maintenance_step`] until nothing is left. Being an
    /// explicit request, it also retries a failed post-conversion `VACUUM`
    /// at once instead of waiting out the background task's pause.
    pub async fn run_maintenance_to_completion(&self) -> SessionResult<()> {
        self.maintenance.shared.clear_compact_failure();
        while self.maintenance_step().await? == MaintenanceState::Pending {}
        Ok(())
    }

    /// Tells the background task that pages were freed (delete or rewind).
    pub(super) fn wake_maintenance(&self) {
        self.maintenance.shared.wake();
    }

    /// How often the background task has started its idle wait.
    #[cfg(any(test, feature = "test-support"))]
    pub fn maintenance_idle_waits(&self) -> u64 {
        self.maintenance.shared.idle_waits()
    }

    /// Steps the background task has completed.
    #[cfg(any(test, feature = "test-support"))]
    pub fn maintenance_task_steps(&self) -> u64 {
        self.maintenance.shared.task_steps()
    }

    /// The background task's join handle, for tests of its lifetime.
    #[cfg(any(test, feature = "test-support"))]
    pub fn take_maintenance_task(&self) -> Option<tokio::task::JoinHandle<()>> {
        self.maintenance.take_task()
    }

    /// Checks the content store invariant (every reference has a link row,
    /// every link row a reference, no blob is unlinked, every hash matches)
    /// and returns the problems found; empty when it holds.
    pub async fn verify_content_store(&self) -> SessionResult<Vec<String>> {
        self.run_blocking(|conn| content_store::verify(conn)).await
    }

    /// Entries, bytes and references of the content store.
    pub async fn content_store_stats(&self) -> SessionResult<ContentStats> {
        self.run_blocking(|conn| content_store::stats(conn)).await
    }

    pub(super) async fn run_blocking<F, R>(&self, f: F) -> SessionResult<R>
    where
        F: FnOnce(&mut Connection) -> Result<R, rusqlite::Error> + Send + 'static,
        R: Send + 'static,
    {
        blocking::with_conn_sqlite(&self.conn, f).await
    }

    pub(super) async fn run_blocking_session<F, R>(&self, f: F) -> SessionResult<R>
    where
        F: FnOnce(&mut Connection) -> SessionResult<R> + Send + 'static,
        R: Send + 'static,
    {
        blocking::with_conn(&self.conn, f).await
    }

    /// Helper: Resolve session public_id → internal i64
    pub(super) async fn resolve_session_internal_id(
        &self,
        session_public_id: &str,
    ) -> SessionResult<i64> {
        let session_public_id_owned = session_public_id.to_string();
        let error_value = session_public_id_owned.clone();
        self.run_blocking(move |conn| {
            conn.query_row(
                "SELECT id FROM sessions WHERE public_id = ?",
                rusqlite::params![session_public_id_owned],
                |row| row.get(0),
            )
        })
        .await
        .map_err(|err| match err {
            ref e @ SessionError::Database(_) if e.is_no_rows() => {
                SessionError::SessionNotFound(error_value.clone())
            }
            other => other,
        })
    }
}
