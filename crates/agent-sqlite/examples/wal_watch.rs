//! Samples the write-ahead log of a session database for a few seconds and
//! prints how much was written to it (design D1 of
//! `reduce-journal-write-amplification`).
//!
//! ```text
//! cargo run -p querymt-agent-sqlite --example wal_watch --features test-support \
//!     -- <path/to/sessions.db> [--secs N]
//! ```
//!
//! Only the `<db>-wal` file is opened, read-only, and only its frame headers
//! are read; the database itself is never opened. It is safe to point at a
//! database that an agent is using. The default window is 60 seconds.
//!
//! The log is polled every 100 ms. Frames written and then discarded by a log
//! restart between two polls are not seen, so the figures are a lower bound
//! when the log restarts inside the window.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use querymt_agent_sqlite::test_support::{WalStats, read_wal};

const POLL: Duration = Duration::from_millis(100);
const FRAME_HEADER_BYTES: u64 = 24;

struct Args {
    db: PathBuf,
    secs: u64,
}

fn parse_args() -> Result<Args, String> {
    let mut db = None;
    let mut secs = 60;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--secs" {
            let value = args.next().ok_or("--secs needs a number")?;
            secs = value
                .parse()
                .map_err(|_| format!("--secs needs a whole number, got {value:?}"))?;
        } else if arg.starts_with("--") {
            return Err(format!("unknown option {arg}"));
        } else if db.replace(PathBuf::from(arg)).is_some() {
            return Err("only one database path is accepted".into());
        }
    }
    Ok(Args {
        db: db.ok_or("missing database path")?,
        secs,
    })
}

#[derive(Default)]
struct Window {
    commits: usize,
    pages: usize,
    restarts: u32,
    bytes: u64,
}

impl Window {
    fn add(&mut self, commits: usize, pages: usize, page_size: u32) {
        self.commits += commits;
        self.pages += pages;
        self.bytes += pages as u64 * (u64::from(page_size) + FRAME_HEADER_BYTES);
    }

    /// Folds one sample into the window, given the previous one.
    fn observe(&mut self, prev: &WalStats, now: &WalStats) {
        if now.page_size == 0 {
            return; // no log (yet, or any more)
        }
        if prev.page_size == 0 {
            // The first log we see: everything in it is new to the window.
            self.add(now.commits, now.pages, now.page_size);
        } else if prev.salts == now.salts {
            self.add(
                now.commits.saturating_sub(prev.commits),
                now.pages.saturating_sub(prev.pages),
                now.page_size,
            );
        } else {
            // The log restarted: frames of the new log are all new. The
            // checkpoint sequence counts restarts that fell between two polls;
            // a log deleted and created anew starts it over, which is one.
            self.restarts += if now.checkpoint_seq > prev.checkpoint_seq {
                now.checkpoint_seq - prev.checkpoint_seq
            } else {
                1
            };
            self.add(now.commits, now.pages, now.page_size);
        }
    }
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(err) => {
            eprintln!("wal_watch: {err}");
            eprintln!("usage: wal_watch <database path> [--secs N]");
            return ExitCode::from(2);
        }
    };
    let sample = |db: &PathBuf| match read_wal(db) {
        Ok(stats) => Ok(stats),
        Err(err) => Err(format!("cannot read {}-wal: {err}", db.display())),
    };

    let started = Instant::now();
    let deadline = started + Duration::from_secs(args.secs);
    // The window starts with what the log holds now: only later writes count.
    let mut prev = match sample(&args.db) {
        Ok(stats) => stats,
        Err(err) => {
            eprintln!("wal_watch: {err}");
            return ExitCode::FAILURE;
        }
    };
    let mut window = Window::default();
    while Instant::now() < deadline {
        std::thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        match read_wal(&args.db) {
            Ok(now) if now.page_size == 0 && prev.page_size != 0 => {
                // Truncated or removed: keep the generation, so the next log
                // is recognised as a restart, and count all of its frames.
                prev.commits = 0;
                prev.pages = 0;
            }
            Ok(now) => {
                window.observe(&prev, &now);
                prev = now;
            }
            // A checkpoint kept truncating the log under the scan: try again
            // at the next poll.
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => {
                let err = format!("cannot read {}-wal: {err}", args.db.display());
                eprintln!("wal_watch: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    let per_commit = if window.commits == 0 {
        "n/a".to_string()
    } else {
        format!("{:.1}", window.pages as f64 / window.commits as f64)
    };
    println!(
        "wal_watch: {:.1} s, {} commits, {} pages, {:.1} KiB, {} pages/commit, {} log restarts",
        started.elapsed().as_secs_f64(),
        window.commits,
        window.pages,
        window.bytes as f64 / 1024.0,
        per_commit,
        window.restarts,
    );
    ExitCode::SUCCESS
}
