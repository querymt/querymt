//! Panics the app survives (release builds unwind, see the root `Cargo.toml`):
//! background tasks that give an error instead.

use std::panic::AssertUnwindSafe;

use futures::FutureExt as _;
use gpui_kit::{BackgroundExecutor, Task};

/// What the user reads when a task panicked. The panic's own text can hold
/// parts of a chat, so it is not shown.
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
