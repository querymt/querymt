//! Times the first start of an old session database on the new code (task
//! 10.6 of `overhaul-sqlite-session-storage`) and checks that no session
//! changes. Run it on a COPY, never on a database in use, under a temporary
//! `HOME`. It refuses a path inside a `.qmt` or `qmt` directory (the data and
//! backup directories of QueryMT):
//!
//! ```text
//! cargo run --release -p querymt-agent-sqlite --features test-support \
//!     --example measure_upgrade -- <copy/of/sessions.db>
//! ```
//!
//! Phases, each timed: the digest of a sample of sessions before (database
//! opened without migrations); migrations and the one-time `VACUUM` of the
//! open (their own log lines); content conversion; the `VACUUM` after
//! conversion and the incremental vacuum; the digest after. The digests of
//! the sample (the decoded history and events of each session) must be equal.
//!
//! The "before" digest reads through the current readers without migrations,
//! so the copy must already have the re-keyed journal (`0044`, as the
//! released databases do); a database from before `0044` fails in that phase.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::time::Instant;

use querymt_agent_core::session::projection::EventJournal;
use querymt_agent_core::session::store::SessionStore;
use querymt_agent_sqlite::session::sqlite_storage::{MaintenanceState, SqliteStorage};
use rusqlite::{Connection, OpenFlags};

struct Stderr(Instant);

impl log::Log for Stderr {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.target().starts_with("querymt_agent_sqlite")
    }
    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!(
                "[{:>8.1}s] {} {}",
                self.0.elapsed().as_secs_f64(),
                record.level(),
                record.args()
            );
        }
    }
    fn flush(&self) {}
}

fn pick_sessions(path: &PathBuf) -> Vec<String> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut out: Vec<String> = Vec::new();
    for sql in [
        // The sessions with the most parts.
        "SELECT s.public_id FROM sessions s \
         JOIN messages m ON m.session_id = s.id \
         JOIN message_parts p ON p.message_id = m.id \
         GROUP BY s.id ORDER BY COUNT(*) DESC LIMIT 3",
        // A spread of ordinary sessions.
        "SELECT public_id FROM sessions WHERE id % 97 = 13 LIMIT 5",
    ] {
        let mut stmt = conn.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
        for row in rows {
            let id = row.unwrap();
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

/// Hash of everything a session reads back: its history and its events.
async fn digest(storage: &SqliteStorage, sessions: &[String]) -> Vec<(String, usize, usize, u64)> {
    let mut out = Vec::new();
    for session in sessions {
        let mut hasher = DefaultHasher::new();
        let history = storage.get_history(session).await.unwrap();
        for message in &history {
            format!("{} {:?}", message.id, message.parts).hash(&mut hasher);
        }
        let events = storage
            .load_session_stream(session, None, None)
            .await
            .unwrap();
        for event in &events {
            event.stream_seq.hash(&mut hasher);
            format!("{:?}", event.kind).hash(&mut hasher);
        }
        out.push((
            session.clone(),
            history.len(),
            events.len(),
            hasher.finish(),
        ));
    }
    out
}

fn state(storage: &SqliteStorage, key: &str) -> i64 {
    let conn = storage.conn();
    let conn = conn.lock();
    conn.query_row(
        "SELECT value FROM storage_maintenance WHERE key = ?1",
        [key],
        |r| r.get(0),
    )
    .unwrap_or(-1)
}

/// The database to measure: an existing file outside every `.qmt`
/// directory. The run converts and vacuums the file in place, so it must
/// never be a database in use (`~/.qmt/sessions.db` and its backups).
fn copy_path() -> PathBuf {
    let arg = std::env::args()
        .nth(1)
        .expect("usage: measure_upgrade <copy of sessions.db>");
    let path = std::fs::canonicalize(&arg)
        .unwrap_or_else(|err| panic!("{arg}: {err}; pass an existing copy of the database"));
    assert!(path.is_file(), "{}: not a regular file", path.display());
    assert!(
        !path.components().any(|part| part
            .as_os_str()
            .to_str()
            .is_some_and(|p| p == ".qmt" || p == "qmt")),
        "{}: lies in a QueryMT data or backup directory; copy it elsewhere \
         (for example with `VACUUM INTO`) and pass the copy",
        path.display()
    );
    path
}

#[tokio::main]
async fn main() {
    let path = copy_path();
    let start = Instant::now();
    log::set_boxed_logger(Box::new(Stderr(start))).unwrap();
    log::set_max_level(log::LevelFilter::Info);

    let sessions = pick_sessions(&path);
    println!("sampled {} sessions", sessions.len());

    let t = Instant::now();
    let before = {
        let storage = SqliteStorage::connect_with_options(path.clone(), false)
            .await
            .unwrap();
        digest(&storage, &sessions).await
    };
    println!("digest before: {:.1}s", t.elapsed().as_secs_f64());
    for (id, messages, events, hash) in &before {
        println!("  {id}: {messages} messages, {events} events, {hash:016x}");
    }

    // Migrations and the one-time VACUUM happen in the open (own log lines).
    let t = Instant::now();
    let storage = SqliteStorage::connect_without_maintenance_task(path.clone())
        .await
        .unwrap();
    println!(
        "open (migrations + first VACUUM): {:.1}s",
        t.elapsed().as_secs_f64()
    );

    let t = Instant::now();
    let mut steps = 0u64;
    while state(&storage, "parts_done") < state(&storage, "parts_target")
        || state(&storage, "events_done") < state(&storage, "events_target")
    {
        storage.maintenance_step().await.unwrap();
        steps += 1;
        if steps.is_multiple_of(500) {
            println!(
                "  conversion: {steps} steps, parts {}/{}, events {}/{}, {:.0}s",
                state(&storage, "parts_done"),
                state(&storage, "parts_target"),
                state(&storage, "events_done"),
                state(&storage, "events_target"),
                t.elapsed().as_secs_f64()
            );
        }
    }
    println!(
        "conversion: {:.1}s in {steps} steps",
        t.elapsed().as_secs_f64()
    );

    let t = Instant::now();
    while storage.maintenance_step().await.unwrap() == MaintenanceState::Pending {}
    println!(
        "after conversion (VACUUM, incremental vacuum, optimize): {:.1}s",
        t.elapsed().as_secs_f64()
    );
    println!(
        "compacted_after_conversion = {}",
        state(&storage, "compacted_after_conversion")
    );

    let problems = storage.verify_content_store().await.unwrap();
    println!(
        "content_store::verify: {}",
        if problems.is_empty() {
            "ok".to_string()
        } else {
            format!(
                "{} problems, first: {:?}",
                problems.len(),
                &problems[..problems.len().min(5)]
            )
        }
    );

    let t = Instant::now();
    let after = digest(&storage, &sessions).await;
    println!("digest after: {:.1}s", t.elapsed().as_secs_f64());
    let equal = before == after;
    println!("sampled sessions identical before and after: {equal}");
    println!("total: {:.1}s", start.elapsed().as_secs_f64());
    if !equal || !problems.is_empty() {
        std::process::exit(1);
    }
}
