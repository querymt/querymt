//! Background maintenance of a session database (design D7): converting rows
//! written before the content store existed, and returning free pages to the
//! file system.
//!
//! [`step`] is one bounded unit of work in one transaction. The conversion
//! visits only rows in `(done, target]` of `storage_maintenance`: those hold
//! plain text (design D4), every row above the target was written by
//! `content_store::intern` and must never be interned again. The row update
//! and the advance of the cursor are one transaction, so readers, which use
//! the same bounds, never see a converted row flagged plain or the reverse.

use std::path::Path;
use std::sync::Arc;
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use tokio::sync::Notify;

use super::content_store;

/// Rows converted by one step, at most.
const STEP_ROWS: i64 = 200;
/// Stored text converted by one step, at most (a step always takes one row,
/// however long it is).
const STEP_BYTES: usize = 4 * 1024 * 1024;
/// Pages returned by one incremental vacuum step.
const VACUUM_PAGES: i64 = 2000;
/// Pause between two steps while work is pending.
const STEP_PAUSE: Duration = Duration::from_millis(50);
/// Sleep of an idle task that is not woken by a delete or rewind.
const IDLE_SLEEP: Duration = Duration::from_secs(600);
/// Wait before a failed step is tried again.
const RETRY_SLEEP: Duration = Duration::from_secs(60);
/// `PRAGMA optimize` runs at most this often.
const OPTIMIZE_EVERY: Duration = Duration::from_secs(3600);
/// A failed post-conversion `VACUUM` is not tried again by the background
/// task before this much time has passed (a later open tries it at once).
const COMPACT_RETRY: Duration = Duration::from_secs(3600);
/// Key in `storage_maintenance` that records the post-conversion `VACUUM`
/// (value 1 once it ran, or was not needed).
const COMPACTED_KEY: &str = "compacted_after_conversion";

/// Result of one maintenance step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintenanceState {
    /// More work remains; call again.
    Pending,
    /// Nothing is left to convert or return.
    Idle,
}

/// State shared between the storage and its background task.
pub(super) struct Shared {
    notify: Notify,
    stop: AtomicBool,
    last_optimize: Mutex<Option<Instant>>,
    /// When the post-conversion `VACUUM` last failed in this process.
    compact_failed: Mutex<Option<Instant>>,
    /// How often the background task has started its idle wait; tests use it
    /// to know the task is parked before they act.
    idle_waits: std::sync::atomic::AtomicU64,
    /// Steps the background task has completed; tests use it to show that
    /// work ran during a measured interval.
    task_steps: std::sync::atomic::AtomicU64,
}

impl Shared {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            notify: Notify::new(),
            stop: AtomicBool::new(false),
            // The first `PRAGMA optimize` waits a full interval: run at open,
            // it would record the statistics of a nearly empty database (a
            // new one), and SQLite would plan with them until the next run.
            last_optimize: Mutex::new(Some(Instant::now())),
            compact_failed: Mutex::new(None),
            idle_waits: std::sync::atomic::AtomicU64::new(0),
            task_steps: std::sync::atomic::AtomicU64::new(0),
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn task_steps(&self) -> u64 {
        self.task_steps.load(Ordering::SeqCst)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn idle_waits(&self) -> u64 {
        self.idle_waits.load(Ordering::SeqCst)
    }

    /// Forgets a failed post-conversion `VACUUM`, so the next step tries it
    /// again (an explicit request to run maintenance to completion).
    pub(super) fn clear_compact_failure(&self) {
        *self.compact_failed.lock() = None;
    }

    /// Wakes the background task: a delete or rewind freed pages.
    pub(super) fn wake(&self) {
        self.notify.notify_one();
    }

    pub(super) fn last_optimize(&self) -> &Mutex<Option<Instant>> {
        &self.last_optimize
    }
}

/// Owned by every clone of the storage through an `Arc`; when the last clone
/// goes the background task is told to end.
pub(super) struct Guard {
    pub(super) shared: Arc<Shared>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Guard {
    pub(super) fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            task: Mutex::new(None),
        }
    }

    pub(super) fn set_task(&self, task: tokio::task::JoinHandle<()>) {
        *self.task.lock() = Some(task);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn take_task(&self) -> Option<tokio::task::JoinHandle<()>> {
        self.task.lock().take()
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.notify.notify_one();
    }
}

fn state_value(conn: &Connection, key: &str) -> Result<i64, rusqlite::Error> {
    conn.prepare_cached("SELECT value FROM storage_maintenance WHERE key = ?1")?
        .query_row([key], |row| row.get(0))
}

fn set_state(conn: &Connection, key: &str, value: i64) -> Result<(), rusqlite::Error> {
    conn.prepare_cached("UPDATE storage_maintenance SET value = ?2 WHERE key = ?1")?
        .execute(params![key, value])?;
    Ok(())
}

/// Which table a conversion pass works on.
struct Table {
    /// Name of the cursor keys: `parts` or `events`.
    prefix: &'static str,
    select: &'static str,
    update: &'static str,
    link: fn(&Connection, i64, &[i64]) -> Result<(), rusqlite::Error>,
}

const PARTS: Table = Table {
    prefix: "parts",
    select: "SELECT id, content_json FROM message_parts \
             WHERE id > ?1 AND id <= ?2 ORDER BY id LIMIT ?3",
    update: "UPDATE message_parts SET content_json = ?1 WHERE id = ?2",
    link: content_store::link_part,
};

const EVENTS: Table = Table {
    prefix: "events",
    select: "SELECT stream_seq, payload_json FROM event_journal \
             WHERE stream_seq > ?1 AND stream_seq <= ?2 ORDER BY stream_seq LIMIT ?3",
    update: "UPDATE event_journal SET payload_json = ?1 WHERE stream_seq = ?2",
    link: content_store::link_event,
};

/// Converts one batch of `table`. Returns whether the table had rows left to
/// visit (and so whether the step did any conversion work).
fn convert(conn: &mut Connection, table: &Table) -> Result<bool, rusqlite::Error> {
    let done_key = format!("{}_done", table.prefix);
    let target_key = format!("{}_target", table.prefix);
    // A table with nothing left must not take the write lock: every idle
    // cycle passes here.
    if state_value(conn, &done_key)? >= state_value(conn, &target_key)? {
        return Ok(false);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let done = state_value(&tx, &done_key)?;
    let target = state_value(&tx, &target_key)?;
    if done >= target {
        return Ok(false);
    }

    let mut rows: Vec<(i64, String)> = Vec::new();
    let mut bytes = 0usize;
    let mut cut = false;
    {
        let mut stmt = tx.prepare_cached(table.select)?;
        let mut cursor = stmt.query(params![done, target, STEP_ROWS])?;
        while let Some(row) = cursor.next()? {
            let id: i64 = row.get(0)?;
            let text: String = row.get(1)?;
            // A row that would take the batch over the limit waits for the
            // next step, unless it is the first.
            if !rows.is_empty() && bytes + text.len() > STEP_BYTES {
                cut = true;
                break;
            }
            bytes += text.len();
            rows.push((id, text));
            if bytes >= STEP_BYTES {
                cut = true;
                break;
            }
        }
    }

    for (id, text) in &rows {
        let interned = content_store::intern(&tx, text)?;
        if interned.text != *text {
            tx.prepare_cached(table.update)?
                .execute(params![interned.text, id])?;
        }
        (table.link)(&tx, *id, &interned.blob_ids)?;
    }

    // A batch that ended before the row or byte limit saw every row left.
    let exhausted = !cut && (rows.len() as i64) < STEP_ROWS;
    let new_done = match rows.last() {
        Some((id, _)) if !exhausted => *id,
        _ => target,
    };
    set_state(&tx, &done_key, new_done)?;
    tx.commit()?;
    Ok(true)
}

fn free_pages(conn: &Connection) -> Result<i64, rusqlite::Error> {
    conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))
}

/// Logical size of the database: pages in use plus free pages.
fn database_bytes(conn: &Connection) -> Result<i64, rusqlite::Error> {
    let pages: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    let page_size: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    Ok(pages * page_size)
}

fn mark_compacted(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.prepare_cached(
        "INSERT INTO storage_maintenance (key, value) VALUES (?1, 1) \
         ON CONFLICT(key) DO UPDATE SET value = 1",
    )?
    .execute([COMPACTED_KEY])?;
    Ok(())
}

/// The one-time full `VACUUM` after content conversion (design D7).
///
/// Incremental vacuum returns free pages but leaves half-empty B-tree pages:
/// rows that shrank when their text moved into the content store keep their
/// pages. A full `VACUUM` rebuilds every table and index compactly. It runs
/// once, when both conversion cursors have reached their targets, and
/// `storage_maintenance` records that it ran. A database with nothing to
/// convert (both targets 0: a fresh one) and an in-memory database are marked
/// done without running it.
///
/// It needs free disk space of up to twice the database and blocks the
/// connection while it runs. A failure (busy, disk full) is a warning with the
/// duration, is not an error, and leaves the key unset: the background task
/// tries again after [`COMPACT_RETRY`], and every later open tries again.
fn compact_once(conn: &Connection, shared: &Shared) -> Result<(), rusqlite::Error> {
    let recorded: Option<i64> = conn
        .query_row(
            "SELECT value FROM storage_maintenance WHERE key = ?1",
            [COMPACTED_KEY],
            |row| row.get(0),
        )
        .optional()?;
    if recorded == Some(1) {
        return Ok(());
    }
    let converted =
        state_value(conn, "parts_target")? > 0 || state_value(conn, "events_target")? > 0;
    let file: Option<String> = conn
        .query_row(
            "SELECT file FROM pragma_database_list WHERE name = 'main'",
            [],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let file = file.unwrap_or_default();
    if !converted || file.is_empty() {
        return mark_compacted(conn);
    }
    if shared
        .compact_failed
        .lock()
        .is_some_and(|at| at.elapsed() < COMPACT_RETRY)
    {
        return Ok(());
    }

    let before = database_bytes(conn)?;
    let free_before = free_pages(conn)?;
    log::info!(
        "content conversion of {file} is finished; running a one-time VACUUM to compact it \
         ({before} bytes, {free_before} free pages). It needs free disk space up to twice the \
         database size and blocks the database until it ends."
    );
    let started = Instant::now();
    match conn.execute_batch("VACUUM") {
        Ok(()) => {
            // The vacuumed copy sits in the log until it is checkpointed.
            let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
            let after = database_bytes(conn)?;
            log::info!(
                "VACUUM of {file} after conversion took {:?}: {before} bytes before, {after} \
                 bytes after",
                started.elapsed()
            );
            mark_compacted(conn)
        }
        Err(err) => {
            log::warn!(
                "VACUUM of {file} after conversion failed after {:?}: {err}; the database stays \
                 usable and the next maintenance cycle or open tries again",
                started.elapsed()
            );
            *shared.compact_failed.lock() = Some(Instant::now());
            Ok(())
        }
    }
}

/// One bounded unit of maintenance (design D7): a batch of part conversion,
/// else a batch of event conversion, else the one-time `VACUUM` after
/// conversion, else an incremental vacuum step and, at most once an hour,
/// `PRAGMA optimize`.
pub(super) fn step(
    conn: &mut Connection,
    shared: &Shared,
) -> Result<MaintenanceState, rusqlite::Error> {
    let last_optimize = shared.last_optimize();
    if content_store::exists(conn)? {
        if convert(conn, &PARTS)? || convert(conn, &EVENTS)? {
            return Ok(MaintenanceState::Pending);
        }
        compact_once(conn, shared)?;
    }

    let free = free_pages(conn)?;
    if free > 0 {
        // The pragma returns one row per page it frees: it must be stepped
        // to the end, one step frees a single page.
        let mut vacuum = conn.prepare(&format!("PRAGMA incremental_vacuum({VACUUM_PAGES})"))?;
        let mut rows = vacuum.query([])?;
        while rows.next()?.is_some() {}
        drop(rows);
        drop(vacuum);
        // Move the shortened file out of the log; never waits for readers.
        let _ = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()));
        let left = free_pages(conn)?;
        // A database that is not in incremental mode frees nothing: idle.
        if left > 0 && left < free {
            return Ok(MaintenanceState::Pending);
        }
    }

    let mut last = last_optimize.lock();
    if last.is_none_or(|at| at.elapsed() >= OPTIMIZE_EVERY) {
        // 0x10000: check every table, not only those this connection has
        // queried since it opened; 0x02: analyze the tables whose row count
        // changed enough; 0x10: keep SQLite's default analysis row limit, so
        // the run stays short while it holds the storage connection. A plain
        // `optimize` leaves the statistics of a table that grew tenfold in
        // place when this connection did not touch it.
        conn.execute_batch("PRAGMA optimize=0x10012")?;
        *last = Some(Instant::now());
    }
    Ok(MaintenanceState::Idle)
}

/// Switches a file database to `auto_vacuum = INCREMENTAL`, which an existing
/// database only adopts through a full `VACUUM` (design D7). A failure (the
/// file is open elsewhere, the disk is full) is logged and not fatal: the
/// database stays usable and the next open tries again.
pub(super) fn adopt_incremental_vacuum(conn: &Connection, path: &Path) {
    let mode: i64 = match conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0)) {
        Ok(mode) => mode,
        Err(err) => {
            log::warn!("cannot read SQLite auto_vacuum mode: {err}");
            return;
        }
    };
    if mode == 2 {
        return;
    }
    let size = || std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    let before = size();
    log::info!(
        "session database {} ({} bytes) is switched to incremental vacuum with a one-time VACUUM; \
         it needs free disk space up to twice its size, and builds before this upgrade cannot \
         open the result (restore a copy taken before the upgrade to roll back)",
        path.display(),
        before
    );
    let started = Instant::now();
    let result = conn
        .execute_batch("PRAGMA auto_vacuum = INCREMENTAL")
        .and_then(|()| conn.execute_batch("VACUUM"));
    match result {
        Ok(()) => {
            // Keep the file size honest: the vacuumed copy sits in the log
            // until it is checkpointed.
            let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
            log::info!(
                "VACUUM of {} took {:?}: {} bytes before, {} bytes after",
                path.display(),
                started.elapsed(),
                before,
                size()
            );
        }
        Err(err) => {
            // A log grown by the failed attempt is cut back to
            // `journal_size_limit` when it next restarts.
            log::warn!(
                "VACUUM of {} failed after {:?}: {err}; the database stays usable and the next \
                 open tries again",
                path.display(),
                started.elapsed()
            );
        }
    }
}

/// The background task: calls [`step`] with a pause while work is pending,
/// otherwise sleeps until woken by a delete or rewind, or for ten minutes. It
/// holds only a `Weak` to the connection and ends when the storage is dropped.
pub(super) fn spawn(
    conn: Weak<Mutex<Connection>>,
    shared: Arc<Shared>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            if shared.stop.load(Ordering::SeqCst) {
                return;
            }
            let Some(strong) = conn.upgrade() else {
                return;
            };
            let for_step = Arc::clone(&shared);
            let outcome =
                super::blocking::with_conn_sqlite(&strong, move |conn| step(conn, &for_step)).await;
            drop(strong);
            if outcome.is_ok() {
                shared.task_steps.fetch_add(1, Ordering::SeqCst);
            }
            if shared.stop.load(Ordering::SeqCst) {
                return;
            }
            match outcome {
                Ok(MaintenanceState::Pending) => tokio::time::sleep(STEP_PAUSE).await,
                Ok(MaintenanceState::Idle) => {
                    shared.idle_waits.fetch_add(1, Ordering::SeqCst);
                    let _ = tokio::time::timeout(IDLE_SLEEP, shared.notify.notified()).await;
                }
                Err(err) => {
                    log::warn!("session database maintenance step failed: {err}");
                    let _ = tokio::time::timeout(RETRY_SLEEP, shared.notify.notified()).await;
                }
            }
        }
    })
}
