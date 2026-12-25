//! SQLite fixtures (`cfg(any(test, feature = "test-support"))`).

use crate::session::sqlite_storage::SqliteStorage;
use parking_lot::Mutex;
use querymt_agent_core::session::backend::StorageBackend;
use rusqlite::Connection;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

/// What the current write-ahead log of a database holds (design D1 of
/// `reduce-journal-write-amplification`). Read by [`read_wal`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WalStats {
    /// Page size in bytes (zero when there is no log).
    pub page_size: u32,
    /// Checkpoint sequence of the log header; it grows when the log restarts.
    pub checkpoint_seq: u32,
    /// The two salts of the log header; they change when the log restarts.
    pub salts: (u32, u32),
    /// Frames whose database-size field is non-zero: one per committed
    /// transaction.
    pub commits: usize,
    /// Frames whose salts match the header (pages written to the log).
    pub pages: usize,
    /// The distinct page numbers among those frames.
    pub distinct_pages: BTreeSet<u32>,
}

const WAL_HEADER_LEN: usize = 32;
const WAL_FRAME_HEADER_LEN: usize = 24;
const WAL_MAGIC_PREFIX: u32 = 0x377f_0682;
/// Scans of [`read_wal`] before a log that keeps shrinking is reported.
const WAL_SCAN_ATTEMPTS: usize = 3;

/// Path of the write-ahead log of the database at `db_path` (`<db>-wal`).
pub fn wal_path(db_path: &Path) -> PathBuf {
    let mut name = db_path.as_os_str().to_owned();
    name.push("-wal");
    PathBuf::from(name)
}

fn be32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Reads commits, pages and distinct page numbers of the current log of the
/// database at `db_path`. Only the `-wal` file is opened, read-only, and
/// only the frame headers are read.
///
/// A frame counts when its salts match the log header, so frames left over
/// from before a log restart are ignored; the scan ends at the first frame
/// that does not match, as SQLite's own recovery does. Checksums are not
/// verified. A missing, empty or truncated-header log reports zero. A scan
/// that a concurrent truncation cuts short is started over; when every
/// attempt is cut short the error kind is [`io::ErrorKind::Interrupted`].
/// A header that is not a log, or has an invalid page size, is
/// [`io::ErrorKind::InvalidData`].
pub fn read_wal(db_path: &Path) -> io::Result<WalStats> {
    let mut file = match File::open(wal_path(db_path)) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(WalStats::default()),
        Err(err) => return Err(err),
    };
    // A checkpoint may truncate the log while it is read; such a scan is
    // started over rather than reported half done.
    for _ in 0..WAL_SCAN_ATTEMPTS {
        if let Some(stats) = scan_wal(&mut file)? {
            return Ok(stats);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::Interrupted,
        "the write-ahead log shrank during every read",
    ))
}

/// One pass of [`read_wal`]. `None` when the file shrank under the scan.
fn scan_wal(file: &mut File) -> io::Result<Option<WalStats>> {
    let len = file.metadata()?.len();
    let mut header = [0u8; WAL_HEADER_LEN];
    if len < WAL_HEADER_LEN as u64 {
        return Ok(Some(WalStats::default()));
    }
    file.seek(SeekFrom::Start(0))?;
    match file.read_exact(&mut header) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    if be32(&header[0..4]) & !1 != WAL_MAGIC_PREFIX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a SQLite write-ahead log",
        ));
    }
    let page_size = match be32(&header[8..12]) {
        1 => 65_536,
        size => size,
    };
    if !(512..=65_536).contains(&page_size) || !page_size.is_power_of_two() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("write-ahead log header has an invalid page size {page_size}"),
        ));
    }
    let mut stats = WalStats {
        page_size,
        checkpoint_seq: be32(&header[12..16]),
        salts: (be32(&header[16..20]), be32(&header[20..24])),
        ..WalStats::default()
    };
    let frame_len = WAL_FRAME_HEADER_LEN as u64 + u64::from(page_size);
    let mut offset = WAL_HEADER_LEN as u64;
    let mut frame = [0u8; WAL_FRAME_HEADER_LEN];
    while offset + frame_len <= len {
        // Unbuffered: only the 24-byte frame header is read, never the page.
        file.seek(SeekFrom::Start(offset))?;
        match file.read_exact(&mut frame) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(err) => return Err(err),
        }
        if (be32(&frame[8..12]), be32(&frame[12..16])) != stats.salts {
            break;
        }
        stats.pages += 1;
        stats.distinct_pages.insert(be32(&frame[0..4]));
        if be32(&frame[4..8]) != 0 {
            stats.commits += 1;
        }
        offset += frame_len;
    }
    Ok(Some(stats))
}

/// Creates an in-memory SQLite connection with the full agent schema initialized.
pub fn sqlite_conn_with_schema() -> Arc<Mutex<Connection>> {
    let mut conn = Connection::open_in_memory().expect("open in-memory sqlite");
    crate::session::sqlite_storage::migrate_for_test(&mut conn).expect("initialize schema");
    Arc::new(Mutex::new(conn))
}

/// In-memory SQLite storage with no agent.
pub struct TestStorage {
    pub storage: Arc<SqliteStorage>,
    pub _tempdir: TempDir,
}

impl TestStorage {
    pub async fn new() -> Self {
        let tempdir = TempDir::new().expect("create temp dir");
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("create in-memory sqlite"),
        );
        Self {
            storage,
            _tempdir: tempdir,
        }
    }

    pub fn session_store(&self) -> Arc<dyn querymt_agent_core::session::store::SessionStore> {
        self.storage.session_store()
    }

    pub fn event_journal(&self) -> Arc<dyn querymt_agent_core::session::projection::EventJournal> {
        self.storage.event_journal()
    }
}

#[cfg(test)]
mod wal_reader_tests {
    use super::*;

    /// A file database in WAL mode with auto-checkpoint off and one table.
    /// The connection stays open: closing the last one removes the log.
    fn wal_database() -> (TempDir, PathBuf, Connection) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("wal.db");
        let conn = Connection::open(&path).unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        conn.execute_batch(
            "PRAGMA wal_autocheckpoint = 0; CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);",
        )
        .unwrap();
        (dir, path, conn)
    }

    #[test]
    fn wal_reader_counts_ten_single_row_transactions_as_ten_commits() {
        let (_dir, path, conn) = wal_database();
        let before = read_wal(&path).unwrap();
        for i in 0..10 {
            conn.execute("INSERT INTO t (v) VALUES (?1)", [format!("row {i}")])
                .unwrap();
        }
        let after = read_wal(&path).unwrap();
        assert_eq!(after.commits - before.commits, 10);
        assert!(after.pages >= before.pages + 10);
        assert!(after.distinct_pages.len() < after.pages, "pages repeat");
        assert_eq!(after.salts, before.salts, "no restart in between");
    }

    #[test]
    fn wal_reader_counts_one_transaction_of_ten_rows_as_one_commit() {
        let (_dir, path, conn) = wal_database();
        let before = read_wal(&path).unwrap();
        conn.execute_batch("BEGIN;").unwrap();
        for i in 0..10 {
            conn.execute("INSERT INTO t (v) VALUES (?1)", [format!("row {i}")])
                .unwrap();
        }
        conn.execute_batch("COMMIT;").unwrap();
        let after = read_wal(&path).unwrap();
        assert_eq!(after.commits - before.commits, 1);
        assert!(after.pages > before.pages);
    }

    #[test]
    fn wal_reader_reports_zero_without_a_wal_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("rollback.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY);")
            .unwrap();
        assert!(!wal_path(&path).exists());
        assert_eq!(read_wal(&path).unwrap(), WalStats::default());
        let missing = dir.path().join("missing.db");
        assert_eq!(read_wal(&missing).unwrap(), WalStats::default());
    }

    #[test]
    fn wal_reader_rejects_an_invalid_page_size() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("bad.db");
        let mut header = [0u8; WAL_HEADER_LEN + WAL_FRAME_HEADER_LEN];
        header[0..4].copy_from_slice(&0x377f_0682u32.to_be_bytes());
        header[8..12].copy_from_slice(&1000u32.to_be_bytes());
        std::fs::write(wal_path(&path), header).unwrap();
        let err = read_wal(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn wal_reader_ignores_frames_left_over_from_before_a_log_restart() {
        let (_dir, path, conn) = wal_database();
        for i in 0..5 {
            conn.execute("INSERT INTO t (v) VALUES (?1)", [format!("row {i}")])
                .unwrap();
        }
        let first = read_wal(&path).unwrap();
        assert!(first.commits >= 5);
        conn.query_row("PRAGMA wal_checkpoint(RESTART)", [], |_| Ok(()))
            .unwrap();
        conn.execute("INSERT INTO t (v) VALUES ('after restart')", [])
            .unwrap();
        let second = read_wal(&path).unwrap();
        assert_eq!(second.commits, 1, "only the write after the restart");
        assert_ne!(second.salts, first.salts);
        assert_eq!(second.checkpoint_seq, first.checkpoint_seq + 1);
        let file_frames = (std::fs::metadata(wal_path(&path)).unwrap().len()
            - WAL_HEADER_LEN as u64)
            / (WAL_FRAME_HEADER_LEN as u64 + u64::from(second.page_size));
        assert!(
            file_frames as usize > second.pages,
            "old frames are still in the file and are not counted"
        );
    }
}
