//! The JSON-RPC peer: ids, pending responses, timeouts, flush acks, the inbound dispatcher, the
//! lossless tap and the trace and diagnostics hooks. Nothing here knows an ACP method.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, mpsc, oneshot};

use super::{RpcError, RpcResponseError};
use crate::transport::{Inbound, Transport};

/// Default wait for one request, and for a notification to be flushed.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
enum RpcFailure {
    Response(Value),
    Failed(RpcError),
}

type RpcResult = Result<Value, RpcFailure>;
type Pending = Arc<Mutex<HashMap<i64, oneshot::Sender<RpcResult>>>>;
type Outbound = (String, Option<oneshot::Sender<Result<(), String>>>);
type Taps = Arc<std::sync::Mutex<Vec<mpsc::UnboundedSender<Arc<Value>>>>>;
/// How the connection ended, once it has: later requests fail with it at once.
type Ended = Arc<std::sync::Mutex<Option<RpcError>>>;

/// Which way a traced frame went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Sent to the agent.
    Out,
    /// Received from the agent.
    In,
}

/// Receives every frame the peer writes or reads (the `--trace` hook).
pub trait Trace: Send + Sync {
    fn record(&self, direction: Direction, frame: &Value);
    /// Text that did not parse as JSON.
    fn record_raw(&self, _direction: Direction, _text: &str) {}
}

/// Where the peer's own diagnostics go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Diagnostics {
    /// Standard error, as the CLI and qmcp have always done.
    #[default]
    Stderr,
    Discard,
}

impl Diagnostics {
    pub fn report(&self, message: &str) {
        if matches!(self, Self::Stderr) {
            eprintln!("{message}");
        }
    }
}

/// Settings of one peer.
#[derive(Clone)]
pub struct PeerConfig {
    pub request_timeout: Duration,
    pub diagnostics: Diagnostics,
    pub trace: Option<Arc<dyn Trace>>,
    /// Consulted in order before the built-in handler.
    pub responders: Vec<Arc<dyn Responder>>,
    /// Merged into the `_meta` of every request and notification this peer sends (D4).
    pub meta: Option<Map<String, Value>>,
}

impl Default for PeerConfig {
    fn default() -> Self {
        Self {
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            diagnostics: Diagnostics::default(),
            trace: None,
            responders: Vec::new(),
            meta: None,
        }
    }
}

/// Deep-merge `meta` into the `_meta` of `params`. Leaves already in `params` win. Params that
/// are not an object, or a `_meta` that is not one, are a usage error.
pub fn apply_meta(params: Value, meta: &Map<String, Value>) -> Result<Value> {
    fn merge(base: &Map<String, Value>, over: &Map<String, Value>) -> Map<String, Value> {
        let mut merged = base.clone();
        for (key, value) in over {
            let combined = match (merged.get(key), value) {
                (Some(Value::Object(known)), Value::Object(new)) => {
                    Value::Object(merge(known, new))
                }
                _ => value.clone(),
            };
            merged.insert(key.clone(), combined);
        }
        merged
    }
    let Value::Object(mut params) = params else {
        return Err(anyhow::Error::new(crate::error::CliError::Usage(
            "--meta needs object params to put `_meta` in".into(),
        )));
    };
    let own = match params.remove("_meta") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(own)) => own,
        Some(_) => {
            return Err(anyhow::Error::new(crate::error::CliError::Usage(
                "--meta cannot be merged into a `_meta` that is not an object".into(),
            )));
        }
    };
    params.insert("_meta".into(), Value::Object(merge(meta, &own)));
    Ok(Value::Object(params))
}

/// Writes frames to the connection from inside an inbound handler.
#[derive(Clone)]
pub struct Outgoing {
    tx: mpsc::UnboundedSender<Outbound>,
    trace: Option<Arc<dyn Trace>>,
}

impl Outgoing {
    /// Queue one frame. `false` means the writer is gone.
    pub fn send(&self, frame: &Value) -> bool {
        if let Some(trace) = &self.trace {
            trace.record(Direction::Out, frame);
        }
        self.tx.send((frame.to_string(), None)).is_ok()
    }
}

/// The inbound dispatcher's one slot. It sees every frame that has a `method`, before the taps,
/// and answers requests itself through `out`. Responders and built-ins are composed behind it.
pub trait InboundHandler: Send + Sync + 'static {
    fn handle<'a>(&'a self, frame: &'a Value, out: &'a Outgoing) -> BoxFuture<'a, ()>;
}

/// The answer a [`Responder`] gives to one inbound request.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Result(Value),
    Error {
        code: i64,
        message: String,
        data: Option<Value>,
    },
}

impl Answer {
    /// The JSON-RPC reply frame for request `id`.
    pub fn into_reply(self, id: Value) -> Value {
        match self {
            Answer::Result(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Answer::Error {
                code,
                message,
                data,
            } => {
                let mut reply = error_reply(id, code, message);
                if let Some(data) = data {
                    reply["error"]["data"] = data;
                }
                reply
            }
        }
    }
}

/// An [`Answer`] plus the compact event the answer produces, if any (for example the
/// `permission` event of `--permission ask`).
#[derive(Clone, Debug, PartialEq)]
pub struct Answered {
    pub answer: Answer,
    pub event: Option<Value>,
}

impl From<Answer> for Answered {
    fn from(answer: Answer) -> Self {
        Self {
            answer,
            event: None,
        }
    }
}

/// A table entry that answers inbound requests for the methods it matches. It sits before the
/// built-in handler, so it overrides the built-ins (D5). Each answer runs on its own task, so a
/// slow responder (a program, a person) never stops the reader.
pub trait Responder: Send + Sync + 'static {
    fn matches(&self, method: &str) -> bool;
    fn answer<'a>(&'a self, frame: &'a Value) -> BoxFuture<'a, Answered>;
}

/// Counts answers that are still being produced, so `flush` can wait for their replies.
#[derive(Default)]
struct InFlight {
    count: std::sync::atomic::AtomicUsize,
    notify: tokio::sync::Notify,
}

struct InFlightGuard(Arc<InFlight>);

impl InFlightGuard {
    fn new(inflight: &Arc<InFlight>) -> Self {
        inflight.count.fetch_add(1, Ordering::SeqCst);
        Self(inflight.clone())
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.count.fetch_sub(1, Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }
}

impl InFlight {
    async fn idle(&self) {
        loop {
            let notified = self.notify.notified();
            if self.count.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }
}

/// The dispatcher: the first matching responder answers a request; everything else goes to the
/// built-in handler. Answers are spawned; dropping the dispatcher (the reader task) aborts them.
struct Dispatcher {
    responders: Vec<Arc<dyn Responder>>,
    builtin: Arc<dyn InboundHandler>,
    jobs: std::sync::Mutex<tokio::task::JoinSet<()>>,
    inflight: Arc<InFlight>,
    diagnostics: Diagnostics,
}

impl InboundHandler for Dispatcher {
    fn handle<'a>(&'a self, frame: &'a Value, out: &'a Outgoing) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(id) = frame.get("id") {
                let method = frame["method"].as_str().unwrap_or_default();
                if let Some(responder) = self.responders.iter().find(|r| r.matches(method)) {
                    let responder = responder.clone();
                    let frame = frame.clone();
                    let id = id.clone();
                    let out = out.clone();
                    let guard = InFlightGuard::new(&self.inflight);
                    let diagnostics = self.diagnostics;
                    let mut jobs = self.jobs.lock().expect("jobs lock");
                    while jobs.try_join_next().is_some() {}
                    jobs.spawn(async move {
                        let _guard = guard;
                        // `Answered::event` is for the owner of the responder to emit (the client
                        // wraps its responders for that); the dispatcher only sends the reply.
                        let Answered { answer, .. } = responder.answer(&frame).await;
                        let reply = answer.into_reply(id);
                        if !out.send(&reply) {
                            diagnostics.report(&format!(
                                "inbound error: cannot reply to {}: writer is closed",
                                frame["method"].as_str().unwrap_or_default()
                            ));
                        }
                    });
                    return;
                }
            }
            self.builtin.handle(frame, out).await;
        })
    }
}

/// A handler for callers that need no inbound handling: requests get `-32601`.
pub struct RejectAll;

impl InboundHandler for RejectAll {
    fn handle<'a>(&'a self, frame: &'a Value, out: &'a Outgoing) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(id) = frame.get("id") {
                let method = frame["method"].as_str().unwrap_or_default();
                out.send(&error_reply(
                    id.clone(),
                    -32601,
                    format!("qmacp does not support {method}"),
                ));
            }
        })
    }
}

/// A JSON-RPC error reply.
pub fn error_reply(id: Value, code: i64, message: String) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// One JSON-RPC connection. Dropping it aborts its reader and writer tasks, so a tool call that
/// owns the connection never leaves them running.
pub struct Peer {
    out: Outgoing,
    pending: Pending,
    next_id: AtomicI64,
    taps: Taps,
    ended: Ended,
    /// Set when the peer closed the connection cleanly (a close frame, EOF, exit status 0).
    clean_close: Arc<std::sync::atomic::AtomicBool>,
    /// Responder answers that are still being produced; `flush` waits for them.
    inflight: Arc<InFlight>,
    name: &'static str,
    request_timeout: Duration,
    meta: Option<Map<String, Value>>,
    tasks: [tokio::task::JoinHandle<()>; 2],
}

impl Peer {
    /// Start the reader and writer tasks over `transport`.
    pub fn start(
        transport: Transport,
        handler: Arc<dyn InboundHandler>,
        config: PeerConfig,
    ) -> Self {
        let inflight = Arc::new(InFlight::default());
        let handler: Arc<dyn InboundHandler> = if config.responders.is_empty() {
            handler
        } else {
            Arc::new(Dispatcher {
                responders: config.responders.clone(),
                builtin: handler,
                jobs: std::sync::Mutex::new(tokio::task::JoinSet::new()),
                inflight: inflight.clone(),
                diagnostics: config.diagnostics,
            })
        };
        let Transport {
            name,
            mut sink,
            mut stream,
        } = transport;
        let (tx, mut rx) = mpsc::unbounded_channel::<Outbound>();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let taps: Taps = Arc::default();
        let ended: Ended = Arc::default();
        let clean_close = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let out = Outgoing {
            tx,
            trace: config.trace.clone(),
        };

        let pending_write = pending.clone();
        let ended_write = ended.clone();
        let writer = tokio::spawn(async move {
            while let Some((text, ack)) = rx.recv().await {
                // An empty text is a flush barrier: everything queued before it has been written.
                let result = if text.is_empty() {
                    Ok(())
                } else {
                    sink.send(text).await
                };
                if let Some(ack) = ack {
                    let _ = ack.send(result.clone());
                }
                if let Err(error) = result {
                    let error = RpcError::Transport(error);
                    // The reader's account of the end (an agent exit) wins over a write error.
                    ended_write
                        .lock()
                        .expect("ended lock")
                        .get_or_insert_with(|| error.clone());
                    fail_pending(&pending_write, error).await;
                    return;
                }
            }
            fail_pending(
                &pending_write,
                RpcError::Transport(format!("{name} writer stopped")),
            )
            .await;
        });

        let pending_read = pending.clone();
        let ended_read = ended.clone();
        let taps_read = taps.clone();
        let clean_read = clean_close.clone();
        let out_read = out.clone();
        let diagnostics = config.diagnostics;
        let trace = config.trace;
        let reader = tokio::spawn(async move {
            loop {
                match stream.next().await {
                    Ok(Some(Inbound::Frame { value: frame, .. })) => {
                        if let Some(trace) = &trace {
                            trace.record(Direction::In, &frame);
                        }
                        dispatch(&pending_read, &taps_read, &*handler, &out_read, frame).await;
                    }
                    Ok(Some(Inbound::Raw { text, error })) => {
                        // A trace sees unparseable text too.
                        if let Some(trace) = &trace {
                            trace.record_raw(Direction::In, &text);
                        }
                        diagnostics.report(&if name == "WebSocket" {
                            format!("inbound error: inbound JSON: {error}")
                        } else {
                            format!("{name}: skipped a line that is not JSON: {text}")
                        });
                    }
                    Ok(None) => {
                        let error = RpcError::Transport(format!("{name} connection closed"));
                        *ended_read.lock().expect("ended lock") = Some(error.clone());
                        clean_read.store(true, Ordering::SeqCst);
                        // Subscribers drain what was queued, then see the end.
                        taps_read.lock().expect("taps lock").clear();
                        fail_pending(&pending_read, error).await;
                        return;
                    }
                    Err(error) => {
                        diagnostics.report(&error.to_string());
                        *ended_read.lock().expect("ended lock") = Some(error.clone());
                        taps_read.lock().expect("taps lock").clear();
                        fail_pending(&pending_read, error).await;
                        return;
                    }
                }
            }
        });

        Self {
            out,
            pending,
            next_id: AtomicI64::new(1),
            taps,
            ended,
            clean_close,
            inflight,
            name,
            request_timeout: config.request_timeout,
            meta: config.meta,
            tasks: [writer, reader],
        }
    }

    /// How the connection ended, once it has, and whether the peer closed it cleanly.
    pub fn connection_end(&self) -> Option<(RpcError, bool)> {
        let error = self.ended.lock().expect("ended lock").clone()?;
        Some((error, self.clean_close.load(Ordering::SeqCst)))
    }

    /// Wait until every frame queued so far has been written, including the replies of
    /// responder answers that were still running when it was called. Fails when the writer has
    /// stopped (a frame before the barrier was not written) or does not get there within the
    /// request timeout.
    pub async fn flush(&self) -> Result<()> {
        if tokio::time::timeout(self.request_timeout, self.inflight.idle())
            .await
            .is_err()
        {
            return Err(anyhow::Error::new(RpcError::Timeout {
                method: "flush".into(),
                after: self.request_timeout,
            }));
        }
        // How the connection ended, when it has; otherwise that the writer stopped.
        let stopped =
            || {
                let error = self.ended.lock().expect("ended lock").clone();
                anyhow::Error::new(error.unwrap_or_else(|| {
                    RpcError::Transport(format!("{} writer stopped", self.name))
                }))
            };
        let (ack_tx, ack_rx) = oneshot::channel();
        if self.out.tx.send((String::new(), Some(ack_tx))).is_err() {
            return Err(stopped());
        }
        match tokio::time::timeout(self.request_timeout, ack_rx).await {
            Ok(Ok(result)) => {
                result.map_err(|error| anyhow::Error::new(RpcError::Transport(error)))
            }
            Ok(Err(_)) => Err(stopped()),
            Err(_) => Err(anyhow::Error::new(RpcError::Timeout {
                method: "flush".into(),
                after: self.request_timeout,
            })),
        }
    }

    /// The per-request wait this peer was configured with.
    pub fn request_timeout(&self) -> Duration {
        self.request_timeout
    }

    /// The writer handle, for replies.
    pub fn outgoing(&self) -> Outgoing {
        self.out.clone()
    }

    /// Every inbound frame that has a `method`, losslessly and in order. The reader never waits
    /// for a subscriber. Subscribe before the first request to see early frames.
    pub fn subscribe(&self) -> mpsc::UnboundedReceiver<Arc<Value>> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.taps.lock().expect("taps lock").push(tx);
        rx
    }

    /// Send one request and wait for its response. A peer error is an [`RpcResponseError`];
    /// every other failure is an [`RpcError`].
    pub async fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let params = match &self.meta {
            Some(meta) => apply_meta(params, meta)?,
            None => params,
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        // The end is recorded before pending requests are failed, so a request inserted after
        // that drain sees it here, and one inserted before it is failed by the drain.
        let ended = self.ended.lock().expect("ended lock").clone();
        if let Some(error) = ended {
            self.pending.lock().await.remove(&id);
            return Err(error.into());
        }
        let envelope = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if !self.out.send(&envelope) {
            self.pending.lock().await.remove(&id);
            return Err(RpcError::Transport(format!("{} writer is closed", self.name)).into());
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result.map_err(|error| match error {
                RpcFailure::Response(value) => anyhow::Error::new(RpcResponseError(value)),
                RpcFailure::Failed(error) => anyhow::Error::new(error),
            }),
            Ok(Err(_)) => Err(RpcError::Transport(format!("request {method} was dropped")).into()),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(RpcError::Timeout {
                    method: method.to_owned(),
                    after: timeout,
                }
                .into())
            }
        }
    }

    /// Send one notification and wait until it is flushed, so a per-call client can be dropped.
    pub async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let params = match &self.meta {
            Some(meta) => apply_meta(params, meta)?,
            None => params,
        };
        let envelope = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let (ack_tx, ack_rx) = oneshot::channel();
        if let Some(trace) = &self.out.trace {
            trace.record(Direction::Out, &envelope);
        }
        self.out
            .tx
            .send((envelope.to_string(), Some(ack_tx)))
            .map_err(|_| anyhow::anyhow!("{} writer is closed", self.name))?;
        tokio::time::timeout(self.request_timeout, ack_rx)
            .await
            .with_context(|| format!("{} notification write timed out", self.name))?
            .with_context(|| format!("{} writer stopped before flushing notification", self.name))?
            .map_err(anyhow::Error::msg)
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn fail_pending(pending: &Pending, error: RpcError) {
    for (_, waiter) in pending.lock().await.drain() {
        let _ = waiter.send(Err(RpcFailure::Failed(error.clone())));
    }
}

async fn dispatch(
    pending: &Pending,
    taps: &Taps,
    handler: &dyn InboundHandler,
    out: &Outgoing,
    frame: Value,
) {
    if frame.get("method").is_none() {
        let Some(id) = frame.get("id").and_then(Value::as_i64) else {
            return;
        };
        let result = if let Some(error) = frame.get("error") {
            Err(RpcFailure::Response(error.clone()))
        } else {
            Ok(frame.get("result").cloned().unwrap_or(Value::Null))
        };
        if let Some(waiter) = pending.lock().await.remove(&id) {
            let _ = waiter.send(result);
        }
        return;
    }
    // The handler runs first, so a reply it queues is ahead of any flush a subscriber asks for
    // once it has seen the frame.
    handler.handle(&frame, out).await;
    let mut taps = taps.lock().expect("taps lock");
    if !taps.is_empty() {
        let shared = Arc::new(frame);
        taps.retain(|tap| tap.send(shared.clone()).is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{FrameSink, FrameStream};

    struct ChannelSink(mpsc::UnboundedSender<String>);
    impl FrameSink for ChannelSink {
        fn send(&mut self, text: String) -> BoxFuture<'_, Result<(), String>> {
            let result = self.0.send(text).map_err(|e| e.to_string());
            Box::pin(async move { result })
        }
    }

    struct ChannelStream(mpsc::UnboundedReceiver<String>);
    impl FrameStream for ChannelStream {
        fn next(&mut self) -> BoxFuture<'_, Result<Option<Inbound>, RpcError>> {
            Box::pin(async move { Ok(self.0.recv().await.map(|text| Inbound::parse(&text))) })
        }
    }

    struct Pong;
    impl Responder for Pong {
        fn matches(&self, method: &str) -> bool {
            method == "x/ping"
        }
        fn answer<'a>(&'a self, _frame: &'a Value) -> BoxFuture<'a, Answered> {
            Box::pin(async { Answer::Result(json!({"pong": true})).into() })
        }
    }

    fn pair(
        config: PeerConfig,
    ) -> (
        Peer,
        mpsc::UnboundedSender<String>,
        mpsc::UnboundedReceiver<String>,
    ) {
        let (to_peer, from_agent) = mpsc::unbounded_channel();
        let (to_agent, from_peer) = mpsc::unbounded_channel();
        let transport = Transport {
            name: "test",
            sink: Box::new(ChannelSink(to_agent)),
            stream: Box::new(ChannelStream(from_agent)),
        };
        (
            Peer::start(transport, Arc::new(RejectAll), config),
            to_peer,
            from_peer,
        )
    }

    #[tokio::test]
    async fn peer_correlates_responses_answers_requests_and_taps_every_frame() {
        let (peer, to_peer, mut from_peer) = pair(PeerConfig {
            responders: vec![Arc::new(Pong)],
            ..Default::default()
        });
        let mut tap = peer.subscribe();
        let peer = Arc::new(peer);
        let call = tokio::spawn({
            let peer = peer.clone();
            async move {
                peer.call("a/b", json!({"k": 1}), Duration::from_secs(5))
                    .await
            }
        });
        let sent: Value = serde_json::from_str(&from_peer.recv().await.unwrap()).unwrap();
        assert_eq!(sent["method"], "a/b");
        // Inbound: a responder-matched request, an unmatched one, a notification, then the result.
        for line in [
            json!({"jsonrpc":"2.0","id":"r1","method":"x/ping"}),
            json!({"jsonrpc":"2.0","id":"r2","method":"x/other"}),
            json!({"jsonrpc":"2.0","method":"x/note","params":[1]}),
            json!({"jsonrpc":"2.0","id":sent["id"],"result":{"ok":1}}),
        ] {
            to_peer.send(line.to_string()).unwrap();
        }
        assert_eq!(call.await.unwrap().unwrap(), json!({"ok": 1}));
        // A responder's answer runs on its own task, so the two replies may arrive in either
        // order.
        let mut replies = Vec::new();
        for _ in 0..2 {
            let reply: Value = serde_json::from_str(&from_peer.recv().await.unwrap()).unwrap();
            replies.push((reply["id"].as_str().unwrap().to_owned(), reply));
        }
        let reply = |id: &str| {
            replies
                .iter()
                .find(|(known, _)| known == id)
                .unwrap()
                .1
                .clone()
        };
        assert_eq!(reply("r1")["result"], json!({"pong": true}));
        assert_eq!(reply("r2")["error"]["code"], -32601);
        let methods: Vec<_> = [
            tap.recv().await.unwrap(),
            tap.recv().await.unwrap(),
            tap.recv().await.unwrap(),
        ]
        .iter()
        .map(|frame| frame["method"].as_str().unwrap().to_owned())
        .collect();
        assert_eq!(methods, ["x/ping", "x/other", "x/note"]);
    }

    /// A stream that ends with an agent exit right away.
    struct ExitedStream;
    impl FrameStream for ExitedStream {
        fn next(&mut self) -> BoxFuture<'_, Result<Option<Inbound>, RpcError>> {
            Box::pin(async {
                Err(RpcError::AgentExited {
                    status: Some(3),
                    signal: None,
                    stderr_tail: "boom".into(),
                })
            })
        }
    }

    #[tokio::test]
    async fn a_request_after_the_agent_exited_fails_with_that_exit() {
        let (to_agent, _from_peer) = mpsc::unbounded_channel();
        let peer = Peer::start(
            Transport {
                name: "stdio",
                sink: Box::new(ChannelSink(to_agent)),
                stream: Box::new(ExitedStream),
            },
            Arc::new(RejectAll),
            PeerConfig {
                diagnostics: Diagnostics::Discard,
                ..Default::default()
            },
        );
        // Let the reader record the end.
        while peer.ended.lock().unwrap().is_none() {
            tokio::task::yield_now().await;
        }
        let error = peer
            .call("a/b", json!({}), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<RpcError>(),
                Some(RpcError::AgentExited {
                    status: Some(3),
                    ..
                })
            ),
            "{error:#}"
        );
    }
}
