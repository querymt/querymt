//! The native call seam, the generation thread, slots, the channel and the
//! generation tracker (design D8 to D11, D17, D20).

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use querymt::chat::StreamChunk;
use querymt::error::LLMError;
use vllm_cpp::{StreamControl, StreamEvent, StreamOutcome};

use crate::decode::Decoder;
use crate::error::request_error;
use crate::model::SharedEngine;
use crate::request::NativeRequest;

/// The one native call the provider makes. `vllm_cpp::Engine` implements it;
/// tests implement it with scripted events.
pub(crate) trait ChatDriver: Send + Sync + 'static {
    fn chat_stream(
        &self,
        request_json: &str,
        on_event: &mut dyn FnMut(StreamEvent) -> StreamControl,
    ) -> Result<StreamOutcome, vllm_cpp::Error>;
}

impl ChatDriver for vllm_cpp::Engine {
    fn chat_stream(
        &self,
        request_json: &str,
        on_event: &mut dyn FnMut(StreamEvent) -> StreamControl,
    ) -> Result<StreamOutcome, vllm_cpp::Error> {
        self.chat_stream_json(request_json, on_event)
    }
}

/// A job for a generation thread.
pub(crate) type Job = Box<dyn FnOnce() + Send + 'static>;

/// Starts generation threads. Injected so a failed spawn can be tested.
pub(crate) trait Spawn: Send + Sync + 'static {
    fn spawn(&self, job: Job) -> std::io::Result<()>;
}

/// The production spawner: one named OS thread per generation, never joined.
pub(crate) struct ThreadSpawner;

impl Spawn for ThreadSpawner {
    fn spawn(&self, job: Job) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name("qmt-vllm-cpp-gen".to_owned())
            .spawn(job)
            .map(drop)
    }
}

type ChunkResult = Result<StreamChunk, LLMError>;

/// Running generations of one factory, each with its own stop flag.
#[derive(Default)]
pub(crate) struct GenerationTracker {
    state: Mutex<TrackerState>,
    changed: Condvar,
}

#[derive(Default)]
struct TrackerState {
    next: u64,
    running: HashMap<u64, Arc<AtomicBool>>,
}

/// Registration of one generation. Dropping it leaves the tracker.
pub(crate) struct TrackerGuard {
    tracker: Arc<GenerationTracker>,
    id: u64,
    stop: Arc<AtomicBool>,
}

impl GenerationTracker {
    pub(crate) fn register(self: &Arc<Self>) -> TrackerGuard {
        let stop = Arc::new(AtomicBool::new(false));
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let id = state.next;
        state.next += 1;
        state.running.insert(id, Arc::clone(&stop));
        TrackerGuard {
            tracker: Arc::clone(self),
            id,
            stop,
        }
    }

    /// Flag the generations running now and wait for them to leave, at most `limit`.
    /// Returns how many are still running.
    pub(crate) fn stop_running_and_wait(&self, limit: Duration) -> usize {
        let deadline = Instant::now() + limit;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let ids: Vec<u64> = state.running.keys().copied().collect();
        for stop in state.running.values() {
            stop.store(true, Ordering::SeqCst);
        }
        loop {
            let remaining = ids
                .iter()
                .filter(|id| state.running.contains_key(id))
                .count();
            let now = Instant::now();
            if remaining == 0 || now >= deadline {
                return remaining;
            }
            state = self
                .changed
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl Drop for TrackerGuard {
    fn drop(&mut self) {
        let mut state = self
            .tracker
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.running.remove(&self.id);
        drop(state);
        self.tracker.changed.notify_all();
    }
}

/// Wait for a slot, then start the generation on its own thread. The returned
/// receiver is the only thing the caller owns: dropping it stops the generation
/// at its next native event.
pub(crate) async fn start(
    engine: &Arc<SharedEngine>,
    request: NativeRequest,
) -> Result<UnboundedReceiver<ChunkResult>, LLMError> {
    let slots = Arc::clone(&engine.slots);
    if slots.available_permits() == 0 {
        log::debug!("request waits for a free generation slot");
    }
    let permit = slots.acquire_owned().await.map_err(|_| {
        LLMError::ProviderError("vllm_cpp: the engine's slots are closed".to_owned())
    })?;
    let guard = engine.tracker.register();
    let (tx, rx) = unbounded();
    let owned = Arc::clone(engine);
    let job: Job = Box::new(move || {
        let started = Instant::now();
        log::debug!("generation started");
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            drive(owned.driver.as_ref(), &request, &tx, &guard.stop)
        }));
        let counts = outcome.as_ref().map_or((0, 0), |counts| *counts);
        if let Err(payload) = outcome {
            let message = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_owned());
            let _ = tx.unbounded_send(Err(LLMError::ProviderError(format!(
                "vllm_cpp: generation panicked: {message}"
            ))));
        }
        log::debug!(
            "generation ended after {:?}: {} native events, {} of them keep-alive frames",
            started.elapsed(),
            counts.0,
            counts.1
        );
        // Order matters (design D8): the reply ends, the engine reference goes
        // (native teardown runs here if it was the last), then the slot, and the
        // tracker guard last, so a factory release cannot return before teardown.
        drop(tx);
        drop(owned);
        drop(permit);
        drop(guard);
    });
    engine.spawner.spawn(job).map_err(|err| {
        LLMError::ProviderError(format!("vllm_cpp: cannot start a generation thread: {err}"))
    })?;
    Ok(rx)
}

/// Run one native generation and send its chunks. Returns the number of native
/// events and of keep-alive frames among them, for the debug log.
fn drive(
    driver: &dyn ChatDriver,
    request: &NativeRequest,
    tx: &UnboundedSender<ChunkResult>,
    stop: &AtomicBool,
) -> (usize, usize) {
    let mut decoder = Decoder::new(request.offered.clone());
    let mut failed = false;
    let mut released = false;
    let mut events = 0usize;
    let mut keepalives = 0usize;
    let mut on_event = |event: StreamEvent| {
        events += 1;
        if event.delta.starts_with(':') {
            keepalives += 1;
        }
        if !event.finished {
            if tx.is_closed() {
                return StreamControl::Stop;
            }
            if stop.load(Ordering::SeqCst) {
                released = true;
                return StreamControl::Stop;
            }
        }
        match decoder.push(&event.delta, event.finished) {
            Ok(chunks) => {
                for chunk in chunks {
                    let _ = tx.unbounded_send(Ok(chunk));
                }
                StreamControl::Continue
            }
            Err(err) => {
                failed = true;
                let _ = tx.unbounded_send(Err(err));
                StreamControl::Stop
            }
        }
    };
    let result = driver.chat_stream(&request.json, &mut on_event);
    let counts = (events, keepalives);
    if failed {
        return counts;
    }
    match result {
        Err(err) => {
            let _ = tx.unbounded_send(Err(request_error(&err)));
        }
        Ok(outcome) if outcome.stopped_by_callback => {
            if released && !tx.is_closed() {
                let _ = tx.unbounded_send(Err(LLMError::ProviderError(
                    "vllm_cpp: generation stopped: the provider factory was released".to_owned(),
                )));
            } else {
                log::debug!("generation stopped: the reply is no longer read");
            }
        }
        Ok(_) if !decoder.is_closed() => match decoder.close() {
            Ok(chunks) => {
                for chunk in chunks {
                    let _ = tx.unbounded_send(Ok(chunk));
                }
            }
            Err(err) => {
                let _ = tx.unbounded_send(Err(err));
            }
        },
        Ok(_) => {}
    }
    counts
}

#[cfg(test)]
pub(crate) mod testing {
    //! A scripted driver that speaks native's stream shape (design D22).

    use super::*;
    use std::sync::mpsc;

    pub(crate) enum Step {
        /// Deliver an event.
        Event(String, bool),
        /// Block until the test sends on the paired channel.
        Wait(mpsc::Receiver<()>),
        /// Tell the test that this point was reached.
        Signal(mpsc::Sender<()>),
        /// Return this error.
        Fail(vllm_cpp::Error),
        /// Panic.
        Panic,
        /// Send keep-alive frames until the callback says stop.
        KeepAliveUntilStop,
    }

    #[derive(Default)]
    pub(crate) struct Record {
        pub(crate) calls: usize,
        pub(crate) stopped: usize,
        pub(crate) returned: usize,
        /// For each call, how many earlier calls had returned when it started.
        pub(crate) returned_at_start: Vec<usize>,
    }

    /// Drives scripted steps. Each call takes the next script.
    pub(crate) struct ScriptedDriver {
        pub(crate) scripts: Mutex<std::collections::VecDeque<Vec<Step>>>,
        pub(crate) record: Arc<Mutex<Record>>,
        pub(crate) dropped: Option<mpsc::Sender<()>>,
        pub(crate) name: &'static str,
        pub(crate) requests: Arc<Mutex<Vec<String>>>,
    }

    impl ScriptedDriver {
        pub(crate) fn new(scripts: Vec<Vec<Step>>) -> Self {
            Self {
                scripts: Mutex::new(scripts.into()),
                record: Arc::default(),
                dropped: None,
                name: "driver",
                requests: Arc::default(),
            }
        }
    }

    impl Drop for ScriptedDriver {
        fn drop(&mut self) {
            if let Some(tx) = &self.dropped {
                let _ = tx.send(());
            }
        }
    }

    /// A normal reply: content, finish, usage, terminal event.
    pub(crate) fn reply(text: &str) -> Vec<Step> {
        use crate::decode::tests::native;
        vec![
            Step::Event(native::content(text), false),
            Step::Event(native::finish("stop"), false),
            Step::Event(native::usage(12, 3), false),
            Step::Event(String::new(), true),
        ]
    }

    impl ChatDriver for ScriptedDriver {
        fn chat_stream(
            &self,
            request_json: &str,
            on_event: &mut dyn FnMut(StreamEvent) -> StreamControl,
        ) -> Result<StreamOutcome, vllm_cpp::Error> {
            self.requests
                .lock()
                .unwrap()
                .push(format!("{}:{request_json}", self.name));
            {
                let mut record = self.record.lock().unwrap();
                record.calls += 1;
                let returned = record.returned;
                record.returned_at_start.push(returned);
            }
            let script = self
                .scripts
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| reply("default"));
            let mut result = Ok(StreamOutcome {
                stopped_by_callback: false,
            });
            for step in script {
                match step {
                    Step::Event(delta, finished) => {
                        if on_event(StreamEvent { delta, finished }) == StreamControl::Stop {
                            if !finished {
                                self.record.lock().unwrap().stopped += 1;
                                result = Ok(StreamOutcome {
                                    stopped_by_callback: true,
                                });
                            }
                            break;
                        }
                    }
                    Step::Wait(rx) => {
                        let _ = rx.recv();
                    }
                    Step::Signal(tx) => {
                        let _ = tx.send(());
                    }
                    Step::Fail(err) => {
                        result = Err(err);
                        break;
                    }
                    Step::Panic => panic!("scripted panic"),
                    Step::KeepAliveUntilStop => loop {
                        let event = StreamEvent {
                            delta: ":".to_owned(),
                            finished: false,
                        };
                        if on_event(event) == StreamControl::Stop {
                            self.record.lock().unwrap().stopped += 1;
                            result = Ok(StreamOutcome {
                                stopped_by_callback: true,
                            });
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    },
                }
            }
            self.record.lock().unwrap().returned += 1;
            result
        }
    }

    /// A spawner that fails a set number of times, then spawns threads.
    pub(crate) struct FlakySpawner {
        pub(crate) failures: Mutex<usize>,
    }

    impl Spawn for FlakySpawner {
        fn spawn(&self, job: Job) -> std::io::Result<()> {
            let mut failures = self.failures.lock().unwrap();
            if *failures > 0 {
                *failures -= 1;
                return Err(std::io::Error::other("no thread for you"));
            }
            ThreadSpawner.spawn(job)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::decode::tests::{native, render};
    use crate::model::SharedEngine;
    use futures::StreamExt;
    use serde_json::json;
    use std::sync::mpsc;

    fn engine(driver: ScriptedDriver, slots: u32) -> Arc<SharedEngine> {
        engine_with(driver, slots, Arc::new(ThreadSpawner))
    }

    fn engine_with(
        driver: ScriptedDriver,
        slots: u32,
        spawner: Arc<dyn Spawn>,
    ) -> Arc<SharedEngine> {
        Arc::new(SharedEngine::new(
            Box::new(driver),
            slots,
            2048,
            Arc::default(),
            spawner,
        ))
    }

    fn request() -> NativeRequest {
        NativeRequest {
            json: "{}".to_owned(),
            offered: Default::default(),
        }
    }

    async fn collect(rx: UnboundedReceiver<ChunkResult>) -> Vec<Result<serde_json::Value, String>> {
        rx.map(|item| {
            item.map(|chunk| render(&chunk))
                .map_err(|err| err.to_string())
        })
        .collect()
        .await
    }

    #[tokio::test]
    async fn native_failure_after_output_ends_the_stream_with_an_error() {
        let engine = engine(
            ScriptedDriver::new(vec![vec![
                Step::Event(native::content("hi"), false),
                Step::Fail(vllm_cpp::Error::Runtime {
                    message: "device lost".into(),
                }),
            ]]),
            1,
        );
        let out = collect(start(&engine, request()).await.unwrap()).await;
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], Ok(json!({"text": "hi"})));
        assert!(out[1].as_ref().is_err_and(|e| e.contains("device lost")));
    }

    #[tokio::test]
    async fn dropped_stream_stops_generation() {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let driver = ScriptedDriver::new(vec![vec![
            Step::Event(native::content("first"), false),
            Step::Signal(reached_tx),
            Step::Wait(go_rx),
            Step::Event(native::content("second"), false),
            Step::Event(native::finish("stop"), false),
            Step::Event(String::new(), true),
        ]]);
        let record = Arc::clone(&driver.record);
        let engine = engine(driver, 1);
        let mut rx = start(&engine, request()).await.unwrap();
        assert!(rx.next().await.is_some());
        reached_rx.recv().unwrap();
        drop(rx);
        go_tx.send(()).unwrap();
        // The slot comes back once the driver returned.
        let _permit = engine.slots.clone().acquire_owned().await.unwrap();
        assert_eq!(record.lock().unwrap().stopped, 1);
    }

    #[tokio::test]
    async fn dropping_does_not_wait_for_the_native_engine() {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let driver = ScriptedDriver::new(vec![vec![
            Step::Signal(reached_tx),
            Step::Wait(go_rx),
            Step::Event(native::content("late"), false),
        ]]);
        let record = Arc::clone(&driver.record);
        let engine = engine(driver, 1);
        let rx = start(&engine, request()).await.unwrap();
        reached_rx.recv().unwrap();
        drop(rx);
        // The drop returned while the driver is still inside its step.
        assert_eq!(record.lock().unwrap().returned, 0);
        go_tx.send(()).unwrap();
        let _permit = engine.slots.clone().acquire_owned().await.unwrap();
        assert_eq!(record.lock().unwrap().returned, 1);
    }

    #[tokio::test]
    async fn keep_alive_frame_lets_a_cancel_stop_prompt_processing() {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let driver = ScriptedDriver::new(vec![vec![
            Step::Signal(reached_tx),
            Step::Wait(go_rx),
            Step::Event(":".to_owned(), false),
            Step::Event(native::content("never"), false),
        ]]);
        let record = Arc::clone(&driver.record);
        let engine = engine(driver, 1);
        let rx = start(&engine, request()).await.unwrap();
        reached_rx.recv().unwrap();
        drop(rx);
        go_tx.send(()).unwrap();
        let _permit = engine.slots.clone().acquire_owned().await.unwrap();
        assert_eq!(record.lock().unwrap().stopped, 1);
    }

    #[tokio::test]
    async fn paused_consumer_does_not_block_generation() {
        let mut script: Vec<Step> = (0..10_000)
            .map(|i| Step::Event(native::content(&i.to_string()), false))
            .collect();
        script.extend(reply("end"));
        let driver = ScriptedDriver::new(vec![script]);
        let record = Arc::clone(&driver.record);
        let engine = engine(driver, 1);
        let rx = start(&engine, request()).await.unwrap();
        // Nothing is read until the driver has returned.
        let _permit = engine.slots.clone().acquire_owned().await.unwrap();
        assert_eq!(record.lock().unwrap().returned, 1);
        let out = collect(rx).await;
        assert_eq!(out.len(), 10_000 + 3);
        assert_eq!(
            out.last(),
            Some(&Ok(json!({"done": {"finish_reason": "Stop"}})))
        );
    }

    #[tokio::test]
    async fn panic_in_generation_is_reported() {
        let engine = engine(ScriptedDriver::new(vec![vec![Step::Panic], reply("ok")]), 1);
        let out = collect(start(&engine, request()).await.unwrap()).await;
        assert_eq!(out.len(), 1);
        assert!(
            out[0].as_ref().is_err_and(|e| e.contains("panicked")),
            "{out:?}"
        );
        let out = collect(start(&engine, request()).await.unwrap()).await;
        assert_eq!(
            out.last(),
            Some(&Ok(json!({"done": {"finish_reason": "Stop"}})))
        );
    }

    #[tokio::test]
    async fn extra_request_waits_for_a_free_slot() {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let mut first = vec![Step::Signal(reached_tx), Step::Wait(go_rx)];
        first.extend(reply("one"));
        let driver = ScriptedDriver::new(vec![first, reply("two")]);
        let record = Arc::clone(&driver.record);
        let engine = engine(driver, 1);
        let rx1 = start(&engine, request()).await.unwrap();
        reached_rx.recv().unwrap();
        let second = tokio::spawn({
            let engine = Arc::clone(&engine);
            async move { collect(start(&engine, request()).await.unwrap()).await }
        });
        tokio::task::yield_now().await;
        // The second request has not started while the first holds the slot.
        assert_eq!(record.lock().unwrap().calls, 1);
        go_tx.send(()).unwrap();
        let out1 = collect(rx1).await;
        let out2 = second.await.unwrap();
        assert_eq!(
            out1.last(),
            Some(&Ok(json!({"done": {"finish_reason": "Stop"}})))
        );
        assert_eq!(out2[0], Ok(json!({"text": "two"})));
        assert_eq!(record.lock().unwrap().calls, 2);
    }

    #[tokio::test]
    async fn cancelled_waiting_request_never_starts() {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let mut first = vec![Step::Signal(reached_tx), Step::Wait(go_rx)];
        first.extend(reply("one"));
        let driver = ScriptedDriver::new(vec![first, reply("three")]);
        let record = Arc::clone(&driver.record);
        let engine = engine(driver, 1);
        let rx1 = start(&engine, request()).await.unwrap();
        reached_rx.recv().unwrap();
        {
            let waiting = start(&engine, request());
            futures::pin_mut!(waiting);
            assert!(futures::poll!(waiting.as_mut()).is_pending());
        } // dropped while waiting
        go_tx.send(()).unwrap();
        let _ = collect(rx1).await;
        let out3 = collect(start(&engine, request()).await.unwrap()).await;
        assert_eq!(out3[0], Ok(json!({"text": "three"})));
        assert_eq!(record.lock().unwrap().calls, 2);
    }

    #[tokio::test]
    async fn cancelled_generation_keeps_its_slot_until_the_native_engine_returns() {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let driver = ScriptedDriver::new(vec![
            vec![
                Step::Signal(reached_tx),
                Step::Wait(go_rx),
                Step::Event(native::content("late"), false),
            ],
            reply("next"),
        ]);
        let record = Arc::clone(&driver.record);
        let engine = engine(driver, 1);
        let rx = start(&engine, request()).await.unwrap();
        reached_rx.recv().unwrap();
        drop(rx);
        let waiting = start(&engine, request());
        futures::pin_mut!(waiting);
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        assert_eq!(record.lock().unwrap().returned, 0);
        go_tx.send(()).unwrap();
        let out = collect(waiting.await.unwrap()).await;
        // The waiting request started only after the cancelled one returned.
        assert_eq!(record.lock().unwrap().returned_at_start, vec![0, 1]);
        assert_eq!(out[0], Ok(json!({"text": "next"})));
    }

    #[tokio::test]
    async fn failed_thread_start_frees_the_slot() {
        let engine = engine_with(
            ScriptedDriver::new(vec![reply("served")]),
            1,
            Arc::new(FlakySpawner {
                failures: Mutex::new(1),
            }),
        );
        let err = start(&engine, request()).await.unwrap_err();
        assert!(
            matches!(&err, LLMError::ProviderError(m) if m.contains("cannot start a generation thread")),
            "{err:?}"
        );
        let out = collect(start(&engine, request()).await.unwrap()).await;
        assert_eq!(out[0], Ok(json!({"text": "served"})));
    }
}
