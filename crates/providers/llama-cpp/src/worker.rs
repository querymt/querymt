//! The worker thread that owns the kept context of a loaded model (design D3).
//!
//! A llama.cpp context borrows its model, so it cannot sit in a struct beside the
//! `Arc<LlamaModel>` it borrows from without `unsafe`. The worker holds its own
//! clones of the model, draft model and adapters (the [`Env`]) as locals, and the
//! kept slot as a local declared after them, which borrows from them. Requests are
//! sent to it as jobs. When the last handle goes away the channel closes, the
//! thread returns, and its locals drop in reverse order: the context first, the
//! model after.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

/// What the worker owns, and the slot that borrows from it.
pub(crate) trait Env: Send + 'static {
    /// The kept slot. It borrows from the environment.
    type Slot<'e>
    where
        Self: 'e;

    fn new_slot<'e>(&'e self) -> Self::Slot<'e>;
}

type Job<E> = Box<dyn for<'e> FnOnce(&mut <E as Env>::Slot<'e>, &'e E) + Send + 'static>;

fn boxed<E, F>(job: F) -> Job<E>
where
    E: Env,
    F: for<'e> FnOnce(&mut <E as Env>::Slot<'e>, &'e E) + Send + 'static,
{
    Box::new(job)
}

/// The worker is gone (it panicked or was shut down); a new one must be started.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WorkerGone;

/// Why [`Worker::try_run`] did not run the job.
pub(crate) enum TryRunError<F> {
    /// A job is in progress or queued; the job is handed back.
    Busy(F),
    Gone,
}

/// A handle to the thread. Dropping it stops the thread once its queue is empty and
/// waits for it, so the context and the model are released when the handle goes.
pub(crate) struct Worker<E: Env> {
    tx: Mutex<Option<Sender<Job<E>>>>,
    /// Jobs submitted and not finished.
    pending: Arc<AtomicUsize>,
    alive: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

struct AliveGuard(Arc<AtomicBool>);

impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl<E: Env> Worker<E> {
    /// Start a worker thread that owns `env`.
    pub(crate) fn spawn(env: E, name: &str) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<Job<E>>();
        let alive = Arc::new(AtomicBool::new(true));
        let guard = AliveGuard(Arc::clone(&alive));
        let thread = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                let _guard = guard;
                // Declaration order is drop order in reverse: the slot goes before the env.
                let env = env;
                let mut slot = env.new_slot();
                while let Ok(job) = rx.recv() {
                    job(&mut slot, &env);
                }
            })?;
        Ok(Self {
            tx: Mutex::new(Some(tx)),
            pending: Arc::new(AtomicUsize::new(0)),
            alive,
            thread: Mutex::new(Some(thread)),
        })
    }

    /// Whether the thread is running (a panicked job ends it).
    pub(crate) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Whether a job is in progress or queued.
    #[cfg(test)]
    pub(crate) fn is_busy(&self) -> bool {
        self.pending.load(Ordering::SeqCst) > 0
    }

    /// Queue `job`. The caller has already counted it in `pending`; the count is
    /// released when the job ends or cannot be queued.
    fn submit_reserved<R, F>(&self, job: F) -> Result<mpsc::Receiver<R>, WorkerGone>
    where
        R: Send + 'static,
        F: for<'e> FnOnce(&mut <E as Env>::Slot<'e>, &'e E) -> R + Send + 'static,
    {
        let (result_tx, result_rx) = mpsc::channel();
        // Decrements however the job ends: a panic, or a job that is dropped unrun
        // because it could not be queued.
        struct Done(Arc<AtomicUsize>);
        impl Drop for Done {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let done = Done(Arc::clone(&self.pending));
        let alive = Arc::clone(&self.alive);
        let queued = boxed::<E, _>(move |slot, env| {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(slot, env))) {
                Ok(result) => {
                    // Released before the result is sent, so the caller, once it has
                    // the result, finds the worker idle and can reserve it at once.
                    drop(done);
                    let _ = result_tx.send(result);
                }
                Err(panic) => {
                    // The worker is published as gone before the failed request hears
                    // of it, so no request it wakes is sent to this thread. The job is
                    // not run again: it may have produced part of its output.
                    alive.store(false, Ordering::SeqCst);
                    drop(result_tx);
                    drop(done);
                    std::panic::resume_unwind(panic);
                }
            }
        });
        let sent = {
            let tx = self.tx.lock().unwrap_or_else(PoisonError::into_inner);
            tx.as_ref().map(|tx| tx.send(queued))
        };
        match sent {
            Some(Ok(())) => Ok(result_rx),
            // The queued job is dropped unrun, and its guard releases the count.
            _ => Err(WorkerGone),
        }
    }

    /// Run `job` on the worker and wait for its result, after the jobs queued before.
    ///
    /// # Errors
    ///
    /// [`WorkerGone`] when the worker is not running, or the job panicked.
    pub(crate) fn run<R, F>(&self, job: F) -> Result<R, WorkerGone>
    where
        R: Send + 'static,
        F: for<'e> FnOnce(&mut <E as Env>::Slot<'e>, &'e E) -> R + Send + 'static,
    {
        self.pending.fetch_add(1, Ordering::SeqCst);
        self.submit_reserved(job)?.recv().map_err(|_| WorkerGone)
    }

    /// Like [`Self::run`], but hands the job back when the worker is busy.
    pub(crate) fn try_run<R, F>(&self, job: F) -> Result<R, TryRunError<F>>
    where
        R: Send + 'static,
        F: for<'e> FnOnce(&mut <E as Env>::Slot<'e>, &'e E) -> R + Send + 'static,
    {
        if !self.is_alive() {
            return Err(TryRunError::Gone);
        }
        // Reserve the worker atomically: of two requests that find it idle, only one
        // gets it, and the other runs at once in a context of its own.
        if self
            .pending
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(TryRunError::Busy(job));
        }
        match self.submit_reserved(job) {
            Ok(rx) => rx.recv().map_err(|_| TryRunError::Gone),
            Err(WorkerGone) => Err(TryRunError::Gone),
        }
    }
}

impl<E: Env> Drop for Worker<E> {
    fn drop(&mut self) {
        // Closing the channel ends the loop after the queued jobs.
        self.tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let thread = self
            .thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(thread) = thread
            && thread.thread().id() != std::thread::current().id()
        {
            let _ = thread.join();
        }
    }
}

/// A worker that is started again when it is gone. Shared by every provider
/// built on the same loaded model.
pub(crate) struct SharedWorker<E: Env> {
    make_env: Box<dyn Fn() -> E + Send + Sync>,
    name: String,
    current: Mutex<Option<Arc<Worker<E>>>>,
    /// Whether another model has replaced the worker's model.
    replaced: Arc<AtomicBool>,
}

impl<E: Env> SharedWorker<E> {
    pub(crate) fn new(
        name: impl Into<String>,
        make_env: impl Fn() -> E + Send + Sync + 'static,
    ) -> Self {
        Self {
            make_env: Box::new(make_env),
            name: name.into(),
            current: Mutex::new(None),
            replaced: Arc::default(),
        }
    }

    /// The running worker, without starting one.
    pub(crate) fn peek(&self) -> Option<Arc<Worker<E>>> {
        let current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        current.as_ref().filter(|w| w.is_alive()).map(Arc::clone)
    }

    /// The running worker. One that panicked is replaced; its slot starts empty.
    pub(crate) fn get(&self) -> std::io::Result<Arc<Worker<E>>> {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(worker) = current.as_ref()
            && worker.is_alive()
        {
            return Ok(Arc::clone(worker));
        }
        // The old worker, if any, is dropped here: its thread is already gone.
        let worker = Arc::new(Worker::spawn((self.make_env)(), &self.name)?);
        *current = Some(Arc::clone(&worker));
        Ok(worker)
    }

    /// Another model replaces the worker's model: `release` the kept slot. An idle worker
    /// releases it at once; a busy one as soon as its current job ends, without waiting for
    /// another request on the old model, unless the model is [revived](Self::revive) by then.
    pub(crate) fn replace<F>(&self, release: F)
    where
        F: for<'e> FnOnce(&mut <E as Env>::Slot<'e>, &'e E) + Send + 'static,
    {
        self.replaced.store(true, Ordering::SeqCst);
        let Some(worker) = self.peek() else {
            return;
        };
        let replaced = Arc::clone(&self.replaced);
        let released = worker.try_run(move |slot, env| {
            if replaced.load(Ordering::SeqCst) {
                release(slot, env);
            }
        });
        if let Err(TryRunError::Busy(release)) = released {
            // Queued behind the running job; the thread holds the worker until then.
            let spawned = std::thread::Builder::new()
                .name("llama-cpp-release-replaced".into())
                .spawn(move || {
                    let _ = worker.run(release);
                });
            if let Err(err) = spawned {
                log::warn!("could not defer the release of the replaced kept context: {err}");
            }
        }
    }

    /// The worker's model is in use again: a release that has not run yet keeps the slot.
    pub(crate) fn revive(&self) {
        self.replaced.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    type Log = Arc<Mutex<Vec<&'static str>>>;

    struct TestEnv {
        log: Log,
        model: u32,
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            self.log.lock().unwrap().push("model dropped");
        }
    }

    struct TestSlot<'e> {
        env: &'e TestEnv,
        /// What the kept context holds.
        value: Vec<u32>,
    }

    impl Drop for TestSlot<'_> {
        fn drop(&mut self) {
            self.env.log.lock().unwrap().push("context dropped");
        }
    }

    impl Env for TestEnv {
        type Slot<'e> = TestSlot<'e>;

        fn new_slot<'e>(&'e self) -> TestSlot<'e> {
            TestSlot {
                env: self,
                value: Vec::new(),
            }
        }
    }

    fn worker(log: &Log) -> Worker<TestEnv> {
        Worker::spawn(
            TestEnv {
                log: Arc::clone(log),
                model: 7,
            },
            "test-worker",
        )
        .unwrap()
    }

    /// reuse / Another model is loaded
    #[test]
    fn another_model_is_loaded() {
        let log = Log::default();
        let first = worker(&log);
        first.run(|slot, env| slot.value.push(env.model)).unwrap();
        // The provider loads a different model: the cached model, and with it the
        // worker, is replaced.
        drop(first);
        assert_eq!(
            *log.lock().unwrap(),
            ["context dropped", "model dropped"],
            "the context is released before the model"
        );
    }

    /// reuse / Idle time
    #[test]
    fn idle_time() {
        let log = Log::default();
        let w = worker(&log);
        w.run(|slot, _| slot.value.push(1)).unwrap();
        // No request for a while: the worker has no timer that releases the slot.
        std::thread::sleep(Duration::from_millis(100));
        assert!(w.is_alive());
        let held = w.run(|slot, _| slot.value.clone()).unwrap();
        assert_eq!(held, [1], "the same slot serves the second job");
        assert!(log.lock().unwrap().is_empty());
    }

    /// reuse / Provider built again for the same model
    #[test]
    fn provider_built_again_for_the_same_model() {
        let log = Log::default();
        let log2 = Arc::clone(&log);
        let shared = Arc::new(SharedWorker::new("test", move || TestEnv {
            log: Arc::clone(&log2),
            model: 1,
        }));
        // Two provider instances hold the same shared worker.
        let first = Arc::clone(&shared);
        let second = Arc::clone(&shared);
        first
            .get()
            .unwrap()
            .run(|slot, _| slot.value.push(42))
            .unwrap();
        let seen = second
            .get()
            .unwrap()
            .run(|slot, _| slot.value.clone())
            .unwrap();
        assert_eq!(
            seen,
            [42],
            "the first request of the new instance sees the kept slot"
        );
    }

    #[test]
    fn a_worker_that_panicked_is_replaced_with_an_empty_slot() {
        let log = Log::default();
        let log2 = Arc::clone(&log);
        let shared = SharedWorker::new("test", move || TestEnv {
            log: Arc::clone(&log2),
            model: 1,
        });
        let w = shared.get().unwrap();
        w.run(|slot, _| slot.value.push(1)).unwrap();
        let result = w.run(|_, _| -> u32 { panic!("job failed") });
        assert_eq!(result, Err(WorkerGone));
        while w.is_alive() {
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(w);
        let again = shared
            .get()
            .unwrap()
            .run(|slot, _| slot.value.clone())
            .unwrap();
        assert!(again.is_empty(), "the slot starts empty");
    }

    /// The request whose job panicked hears of it only after the worker is published
    /// as gone, so a retry does not reach the dying thread.
    #[test]
    fn a_panicked_job_is_reported_after_the_worker_is_gone() {
        let log = Log::default();
        let w = worker(&log);
        let result = w.run(|_, _| -> u32 { panic!("job failed") });
        assert_eq!(result, Err(WorkerGone));
        assert!(
            !w.is_alive(),
            "published as gone before the failure is reported"
        );
        assert!(matches!(w.try_run(|_, _| ()), Err(TryRunError::Gone)));
    }

    /// A caller that has its result finds the worker idle at once.
    #[test]
    fn the_worker_is_idle_when_the_result_arrives() {
        let log = Log::default();
        let w = worker(&log);
        for i in 0..200u32 {
            w.run(move |slot, _| slot.value.push(i)).unwrap();
            assert!(
                !w.is_busy(),
                "the reservation is released before the result"
            );
            assert!(w.try_run(|_, _| ()).is_ok());
        }
    }

    /// reuse / Request while the kept context is busy on an unfitted model
    #[test]
    fn request_while_the_kept_context_is_busy_on_an_unfitted_model() {
        let log = Log::default();
        let w = Arc::new(worker(&log));
        w.run(|slot, _| slot.value.push(5)).unwrap();

        // Hold the worker with a blocked job.
        let (started_tx, started_rx) = channel();
        let (release_tx, release_rx) = channel::<()>();
        let holder = {
            let w = Arc::clone(&w);
            std::thread::spawn(move || {
                w.run(move |slot, _| {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    slot.value.push(6);
                })
                .unwrap();
            })
        };
        started_rx.recv().unwrap();
        assert!(w.is_busy());

        // A second request finds the worker busy: it gets its job back and runs in a
        // context of its own, without the slot.
        let own_context_ran = matches!(
            w.try_run(|slot, _| slot.value.push(99)),
            Err(TryRunError::Busy(_))
        );
        assert!(own_context_ran);

        release_tx.send(()).unwrap();
        holder.join().unwrap();
        let held = w.run(|slot, _| slot.value.clone()).unwrap();
        assert_eq!(held, [5, 6], "the slot is unchanged by the second request");
        // Idle again: try_run runs it.
        assert!(w.try_run(|_, _| ()).is_ok());
    }

    /// Runs `during` while a job that a request started holds the worker of a model that is
    /// replaced meanwhile, and returns what the kept slot holds afterwards.
    fn kept_after(during: impl FnOnce(&SharedWorker<TestEnv>)) -> Vec<u32> {
        let log = Log::default();
        let shared = SharedWorker::new("test", move || TestEnv {
            log: Arc::clone(&log),
            model: 1,
        });
        let w = shared.get().unwrap();
        let (started_tx, started_rx) = channel();
        let (finish_tx, finish_rx) = channel::<()>();
        let holder = {
            let w = Arc::clone(&w);
            std::thread::spawn(move || {
                w.run(move |slot, _| {
                    slot.value.push(5);
                    started_tx.send(()).unwrap();
                    finish_rx.recv().unwrap();
                })
                .unwrap();
            })
        };
        started_rx.recv().unwrap();
        let queued = |jobs| {
            while w.pending.load(Ordering::SeqCst) < jobs {
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        shared.replace(|slot, _| slot.value.clear());
        queued(2);
        during(&shared);
        finish_tx.send(()).unwrap();
        holder.join().unwrap();
        // The release is counted already, so an idle worker has run it.
        while w.is_busy() {
            std::thread::sleep(Duration::from_millis(1));
        }
        w.run(|slot, _| slot.value.clone()).unwrap()
    }

    #[test]
    fn a_replaced_model_releases_its_slot_when_its_job_ends() {
        assert!(kept_after(|_| ()).is_empty());
    }

    #[test]
    fn a_model_revived_during_its_job_keeps_its_slot() {
        assert_eq!(kept_after(SharedWorker::revive), [5]);
    }

    #[test]
    fn a_model_replaced_again_after_a_revival_releases_its_slot() {
        let kept = kept_after(|shared| {
            shared.revive();
            shared.replace(|slot, _| slot.value.clear());
        });
        assert!(kept.is_empty());
    }

    #[test]
    fn an_idle_worker_releases_its_slot_at_once() {
        let log = Log::default();
        let shared = SharedWorker::new("test", move || TestEnv {
            log: Arc::clone(&log),
            model: 1,
        });
        let w = shared.get().unwrap();
        w.run(|slot, _| slot.value.push(5)).unwrap();
        shared.replace(|slot, _| slot.value.clear());
        assert!(w.run(|slot, _| slot.value.is_empty()).unwrap());
    }

    /// Of two requests that find the worker idle at the same time, one gets it and the
    /// other is told it is busy instead of queueing behind it.
    #[test]
    fn two_requests_on_an_idle_worker_take_it_once() {
        let log = Log::default();
        let w = Arc::new(worker(&log));
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let (release_tx, release_rx) = channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let (w, barrier, release_rx) = (
                    Arc::clone(&w),
                    Arc::clone(&barrier),
                    Arc::clone(&release_rx),
                );
                std::thread::spawn(move || {
                    barrier.wait();
                    w.try_run(move |_, _| {
                        let _ = release_rx.lock().unwrap().recv();
                    })
                    .is_ok()
                })
            })
            .collect();
        // The one turned away returns while the other still runs; then release it.
        while !threads.iter().any(|t| t.is_finished()) {
            std::thread::sleep(Duration::from_millis(1));
        }
        release_tx.send(()).unwrap();
        let ran: Vec<bool> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(ran.iter().filter(|r| **r).count(), 1, "{ran:?}");
        assert!(!w.is_busy());
    }
}
