//! Panics the app survives (release builds unwind, see the root `Cargo.toml`):
//! background tasks that give an error instead, and a local log of them.

use std::panic::AssertUnwindSafe;

use futures::FutureExt as _;
use gpui_kit::{BackgroundExecutor, Task};

/// What the user reads when a task panicked. The panic's own text can hold
/// parts of a chat, so it stays in the log.
const REASON: &str = "the app hit an internal error";

/// Run `task` on a background thread; the error says that it panicked. Every
/// background task of the app starts here (`source_budget_tests.rs` checks it):
/// on Linux an uncaught panic ends one of GPUI's few worker threads for good,
/// and awaiting the task then panics on the main thread.
#[track_caller]
pub fn background<R: Send + 'static>(
    executor: &BackgroundExecutor,
    task: impl Future<Output = R> + Send + 'static,
) -> Task<Result<R, String>> {
    executor.spawn(caught(task))
}

/// `task`, with a panic as an error.
pub async fn caught<R>(task: impl Future<Output = R>) -> Result<R, String> {
    let result = AssertUnwindSafe(task).catch_unwind().await;
    result.map_err(|_| REASON.to_owned())
}

#[cfg(all(test, not(target_family = "wasm")))]
pub use log::use_log_for_test;
#[cfg(not(target_family = "wasm"))]
pub use log::{delete_log, log_to_file};

/// `panic.log`, beside the app's `state.json`. It is never sent anywhere.
#[cfg(not(target_family = "wasm"))]
mod log {
    use std::collections::HashSet;
    use std::io::Write as _;
    use std::panic::{self, PanicHookInfo};
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    /// A larger file starts again empty.
    const MAX_FILE: u64 = 256 * 1024;
    /// Characters kept of a panic's message.
    const MAX_MESSAGE: usize = 2_000;

    #[cfg(not(test))]
    fn log_path() -> Option<PathBuf> {
        Some(crate::store::persist::state_path()?.with_file_name("panic.log"))
    }

    #[cfg(test)]
    thread_local! {
        static TEST_LOG: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    }

    /// Tests must never touch the user's file: no log, unless one names its own.
    #[cfg(test)]
    fn log_path() -> Option<PathBuf> {
        TEST_LOG.with_borrow(Clone::clone)
    }

    #[cfg(test)]
    pub fn use_log_for_test(path: PathBuf) {
        TEST_LOG.set(Some(path));
    }

    /// Delete the file: it can hold parts of a chat.
    pub fn delete_log() {
        if let Some(path) = log_path()
            && let Err(err) = std::fs::remove_file(&path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("querymt-gpui: failed to delete {}: {err}", path.display());
        }
    }

    /// Log panics to the file as well as to stderr.
    pub fn log_to_file() {
        let Some(path) = log_path() else {
            return;
        };
        let log = PanicLog::new(path);
        let stderr = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            stderr(info);
            log.record_panic(info);
        }));
    }

    struct PanicLog {
        path: PathBuf,
        /// Places in the source that panicked in this run. Each is logged
        /// once: a bad message panics again at every redraw.
        seen: Mutex<HashSet<String>>,
    }

    /// Runs inside the panic hook: nothing here may panic or wait for a lock.
    impl PanicLog {
        fn new(path: PathBuf) -> Self {
            Self {
                path,
                seen: Mutex::default(),
            }
        }

        fn record_panic(&self, info: &PanicHookInfo<'_>) {
            let place = info.location().map(ToString::to_string).unwrap_or_default();
            self.record(&place, info.payload_as_str().unwrap_or("(no message)"));
        }

        fn record(&self, place: &str, message: &str) {
            // Another thread panics right now: logged twice at worst.
            let first = self
                .seen
                .try_lock()
                .map_or(true, |mut seen| seen.insert(place.to_owned()));
            if !first {
                return;
            }
            let thread = std::thread::current();
            let entry = format!(
                "{} {} thread '{}' at {place}\n{}\n\n",
                crate::util::rfc3339_now(),
                crate::util::APP_VERSION,
                thread.name().unwrap_or("unnamed"),
                message.chars().take(MAX_MESSAGE).collect::<String>(),
            );
            let _ = append(&self.path, &entry);
        }
    }

    fn append(path: &Path, entry: &str) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let full = std::fs::metadata(path).is_ok_and(|file| file.len() > MAX_FILE);
        let mut options = std::fs::OpenOptions::new();
        options
            .create(true)
            .append(!full)
            .write(full)
            .truncate(full);
        // It can hold parts of a chat.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path)?.write_all(entry.as_bytes())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_panic_is_logged_once_per_place() {
            let dir = tempfile::tempdir().unwrap();
            let log = PanicLog::new(dir.path().join("app").join("panic.log"));
            for n in 0..500 {
                log.record("markdown.rs:1:2", &format!("{n} {}", "é".repeat(5_000)));
            }
            log.record("other.rs:3:4", "another");
            let text = std::fs::read_to_string(&log.path).unwrap();
            assert_eq!(text.matches("markdown.rs:1:2").count(), 1, "{text}");
            assert!(text.contains(" thread '") && text.contains("other.rs:3:4\nanother"));
            assert!(text.contains(crate::util::APP_VERSION));
            assert!(text.len() < 5_000, "{} bytes", text.len());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::metadata(&log.path).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
        }

        #[test]
        fn the_log_file_does_not_grow_for_ever() {
            let dir = tempfile::tempdir().unwrap();
            let log = PanicLog::new(dir.path().join("panic.log"));
            for n in 0..1_000 {
                log.record(&format!("a.rs:{n}:1"), &"x".repeat(MAX_MESSAGE));
            }
            let size = std::fs::metadata(&log.path).unwrap().len();
            assert!(size <= MAX_FILE + 3_000, "{size} bytes");
            let text = std::fs::read_to_string(&log.path).unwrap();
            assert!(text.contains("a.rs:999:1"), "the newest is there");
        }

        /// The hook must not wait for a lock the panicking thread holds.
        #[test]
        fn a_panic_is_logged_while_the_log_is_locked() {
            let dir = tempfile::tempdir().unwrap();
            let log = PanicLog::new(dir.path().join("panic.log"));
            let held = log.seen.lock().unwrap();
            log.record("a.rs:1:1", "message");
            drop(held);
            assert!(log.path.exists());
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::time::Duration;

    use super::background;

    /// GPUI's real worker threads, one per CPU core.
    #[test]
    fn worker_threads_survive_panicking_tasks() {
        let executor = gpui_kit::platform::background_executor();
        let workers = std::thread::available_parallelism().map_or(2, |n| n.get().max(2));
        for _ in 0..=workers {
            background(&executor, async { panic!("a bad task") }).detach();
        }
        let (done, wait) = std::sync::mpsc::channel();
        background(&executor, async move { done.send(()) }).detach();
        assert_eq!(wait.recv_timeout(Duration::from_secs(10)), Ok(()));
    }

    #[gpui_kit::test]
    async fn an_awaited_task_that_panics_is_an_error(cx: &mut gpui_kit::TestAppContext) {
        let bad = background(&cx.executor(), async {
            if true {
                panic!("a chat text");
            }
        });
        assert_eq!(bad.await, Err(super::REASON.to_owned()));
        assert_eq!(background(&cx.executor(), async { 1 }).await, Ok(1));
    }
}
