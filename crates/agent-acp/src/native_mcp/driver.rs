//! One outgoing MCP operation namespace per ACP connection.

use super::{decode_carrier, decode_reply, encode_request};
use agent_client_protocol::{Client, JsonRpcMessage, v1::ConnectionTo};
use querymt_agent_kernel::acp::protocol::{
    McpRequestId, McpServerAcpId, MessageMcpNotification, MessageMcpRequest,
};
use querymt_agent_kernel::agent::native_mcp::{
    NativeMcpFailure, NativeMcpOperation, NativeMcpPort, NativeMcpProgress,
};
use serde_json::Value;
use std::collections::{HashMap, hash_map::Entry};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::{TaskTracker, task_tracker::TaskTrackerToken};

/// A duplex link uses the edge's ordinary ACP allocator and response table.
/// Signal cancellation once, but return only once the link no longer retains
/// the request or reply. The connection owner must tear down IO if the driver
/// revokes its lifetime after a cleanup timeout.
#[async_trait::async_trait]
pub trait NativeMcpLink: Send + Sync {
    async fn request(
        &self,
        req: MessageMcpRequest,
        cancel: CancellationToken,
    ) -> Result<Value, NativeMcpFailure>;
}

#[async_trait::async_trait]
impl NativeMcpLink for ConnectionTo<Client> {
    async fn request(
        &self,
        req: MessageMcpRequest,
        cancel: CancellationToken,
    ) -> Result<Value, NativeMcpFailure> {
        if self.is_incoming_closed() {
            return Err(NativeMcpFailure::Disconnected);
        }
        if cancel.is_cancelled() {
            return Err(NativeMcpFailure::Cancelled);
        }
        let message = req
            .to_untyped_message()
            .map_err(|_| NativeMcpFailure::InvalidCarrier)?;
        let prepared = self.prepare_request(message);
        let cancellation = prepared.cancellation_handle();
        let response = prepared.block_task();
        tokio::pin!(response);
        let outcome = tokio::select! {
            biased;
            reply = &mut response => reply,
            _ = cancel.cancelled() => {
                // The SDK disarms automatic cancellation when this handle is
                // used, and knows whether the response already settled.
                let _ = cancellation.cancel();
                response.await
            }
        };
        decode_sdk_reply(self, outcome)
    }
}

pub(super) fn decode_sdk_reply(
    sdk: &ConnectionTo<Client>,
    outcome: Result<Value, agent_client_protocol::Error>,
) -> Result<Value, NativeMcpFailure> {
    // Decode raw successes so malformed carriers do not become ACP errors.
    let reply = match outcome {
        Ok(value) => {
            check_payload_size(&value)?;
            Ok(decode_carrier(value)?)
        }
        Err(_) if sdk.is_incoming_closed() => return Err(NativeMcpFailure::Disconnected),
        Err(error) => Err(error),
    };
    decode_reply(reply)
}

pub struct NativeMcpDriver {
    link: Arc<dyn NativeMcpLink>,
    lifetime: CancellationToken,
    next_id: AtomicU64,
    progress_namespace: u128,
    active: Arc<ActiveOperations>,
}

impl NativeMcpDriver {
    pub fn new(link: Arc<dyn NativeMcpLink>, lifetime: CancellationToken) -> Self {
        Self {
            link,
            lifetime,
            next_id: AtomicU64::new(0),
            progress_namespace: rand::random(),
            active: Arc::new(ActiveOperations::default()),
        }
    }

    /// Handle an ID-less provider `mcp/message`. The caller must dispatch by kind
    /// first; this path never acknowledges a notification or treats it as a request.
    pub fn notification(&self, notification: MessageMcpNotification) {
        if notification.method == "notifications/progress" && !self.lifetime.is_cancelled() {
            self.active.progress(notification);
        }
    }

    /// Revoke admission and wait for every admitted local operation to exit.
    /// A transport owner must also close its IO and reap its transport tasks.
    pub async fn shutdown(&self) {
        self.lifetime.cancel();
        {
            let _admission = self
                .active
                .slots
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            self.active.workers.close();
        }
        self.active.workers.wait().await;
    }

    fn next_id(&self) -> Result<McpRequestId, NativeMcpFailure> {
        let id = self
            .next_id
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| NativeMcpFailure::Overloaded)?;
        Ok(McpRequestId::new(format!("native-{id}")))
    }
}

// These budgets cover driver admission and native JSON payloads only. The
// transport must separately bound raw input, output and all retained queues.
const MAX_ACTIVE_OPERATIONS: usize = 8;
const MAX_NATIVE_PAYLOAD_BYTES: usize = 1024 * 1024;
const OPERATION_TIMEOUT: Duration = Duration::from_secs(60);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);

fn check_payload_size(payload: &impl serde::Serialize) -> Result<(), NativeMcpFailure> {
    struct Budget(usize);

    impl io::Write for Budget {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(buf.len())
                .ok_or_else(|| io::Error::other("native MCP payload exceeds its byte budget"))?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    serde_json::to_writer(Budget(MAX_NATIVE_PAYLOAD_BYTES), payload).map_err(|error| {
        if error.is_io() {
            NativeMcpFailure::Overloaded
        } else {
            NativeMcpFailure::InvalidCarrier
        }
    })
}

type OperationKey = (McpServerAcpId, McpRequestId);
type ProgressSender = watch::Sender<Option<NativeMcpProgress>>;

struct ProgressState {
    token: String,
    sender: ProgressSender,
    last: Option<f64>,
    cancel: CancellationToken,
}

#[derive(Default)]
struct ActiveOperations {
    slots: Mutex<HashMap<OperationKey, Option<ProgressState>>>,
    workers: TaskTracker,
}

impl ActiveOperations {
    fn admit(
        self: &Arc<Self>,
        server: &McpServerAcpId,
        id: &McpRequestId,
        progress: Option<ProgressState>,
        lifetime: &CancellationToken,
    ) -> Result<(ActiveOperation, TaskTrackerToken), NativeMcpFailure> {
        let key = (server.clone(), id.clone());
        let mut operations = self.slots.lock().unwrap_or_else(|err| err.into_inner());
        if lifetime.is_cancelled() {
            return Err(NativeMcpFailure::Disconnected);
        }
        let full = operations.len() >= MAX_ACTIVE_OPERATIONS;
        match operations.entry(key.clone()) {
            Entry::Occupied(_) => Err(NativeMcpFailure::DuplicateOperation),
            Entry::Vacant(_) if full => Err(NativeMcpFailure::Overloaded),
            Entry::Vacant(slot) => {
                slot.insert(progress);
                Ok((
                    ActiveOperation {
                        table: self.clone(),
                        key,
                    },
                    self.workers.token(),
                ))
            }
        }
    }

    fn progress(&self, notification: MessageMcpNotification) {
        let Some(params) = notification.params else {
            return;
        };
        if params.get("_meta").is_some_and(|meta| !meta.is_object()) {
            return;
        }
        let Some(token) = params.get("progressToken").and_then(Value::as_str) else {
            return;
        };
        let Some(progress) = params.get("progress").and_then(Value::as_f64) else {
            return;
        };
        let total = match params.get("total") {
            None => None,
            Some(Value::Number(total)) => total.as_f64(),
            Some(_) => return,
        };
        let message = match params.get("message") {
            None => None,
            Some(Value::String(message)) if message.len() <= 4096 => Some(message.clone()),
            Some(_) => return,
        };

        let mut operations = self.slots.lock().unwrap_or_else(|err| err.into_inner());
        let key = (notification.server_id, notification.request_id);
        let Some(Some(state)) = operations.get_mut(&key) else {
            return;
        };
        if state.token != token
            || state.cancel.is_cancelled()
            || state.last.is_some_and(|last| progress <= last)
        {
            return;
        }
        state.last = Some(progress);
        // A watch slot keeps only the latest progress; replies never use it.
        state.sender.send_replace(Some(NativeMcpProgress {
            progress,
            total,
            message,
        }));
    }
}

struct ActiveOperation {
    table: Arc<ActiveOperations>,
    key: OperationKey,
}

impl ActiveOperation {
    fn stop_progress(&self) {
        let mut operations = self
            .table
            .slots
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if let Some(state) = operations.get_mut(&self.key) {
            *state = None;
        }
    }
}

impl Drop for ActiveOperation {
    fn drop(&mut self) {
        self.table
            .slots
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(&self.key);
    }
}

#[async_trait::async_trait]
impl NativeMcpPort for NativeMcpDriver {
    async fn request(
        &self,
        server: &McpServerAcpId,
        mut operation: NativeMcpOperation,
    ) -> Result<Value, NativeMcpFailure> {
        if self.lifetime.is_cancelled() {
            return Err(NativeMcpFailure::Disconnected);
        }
        if operation.cancel.is_cancelled() {
            return Err(NativeMcpFailure::Cancelled);
        }
        let deadline = Instant::now() + OPERATION_TIMEOUT;
        let id = self.next_id()?;
        // The writer must observe cancellation and caller drop even if it
        // runs before the operation worker. Never cancel the parent token.
        let cancel = operation.cancel.child_token();
        let progress = operation.progress.take().map(|sender| ProgressState {
            token: format!("{:032x}:{}", self.progress_namespace, id.0),
            sender,
            last: None,
            cancel: cancel.clone(),
        });
        if let Some(state) = &progress {
            if !operation.params.get("_meta").is_some_and(Value::is_object) {
                operation
                    .params
                    .insert("_meta".into(), serde_json::json!({}));
            }
            operation.params["_meta"]["progressToken"] = state.token.clone().into();
        } else if let Some(Value::Object(meta)) = operation.params.get_mut("_meta") {
            meta.remove("progressToken");
        }
        let (active, worker) = self.active.admit(server, &id, progress, &self.lifetime)?;
        let req = encode_request(
            server.clone(),
            id,
            operation.method,
            operation.params,
            operation.attribution,
            None,
        );
        check_payload_size(&req)?;
        let (terminal, outcome) = oneshot::channel();
        let _caller_guard = cancel.clone().drop_guard();
        let wait = OperationWait {
            active,
            lifetime: self.lifetime.clone(),
            cancel,
            deadline,
            terminal,
        };
        let link = self.link.clone();
        tokio::spawn(async move {
            let _worker = worker;
            wait.run(link, req).await;
        });
        let settled = outcome.await.map_err(|_| NativeMcpFailure::Disconnected)?;
        settled.result
    }
}

struct OperationWait {
    active: ActiveOperation,
    lifetime: CancellationToken,
    cancel: CancellationToken,
    deadline: Instant,
    terminal: oneshot::Sender<TerminalOutcome>,
}

struct TerminalOutcome {
    result: Result<Value, NativeMcpFailure>,
    _unread: Option<ActiveOperation>,
}

impl OperationWait {
    async fn run(self, link: Arc<dyn NativeMcpLink>, req: MessageMcpRequest) {
        let Self {
            active,
            lifetime,
            cancel,
            deadline,
            terminal,
        } = self;
        let before_start = if lifetime.is_cancelled() {
            Some(NativeMcpFailure::Disconnected)
        } else if cancel.is_cancelled() {
            Some(NativeMcpFailure::Cancelled)
        } else if Instant::now() >= deadline {
            Some(NativeMcpFailure::TimedOut)
        } else {
            None
        };
        if let Some(error) = before_start {
            drop(active);
            let _ = terminal.send(TerminalOutcome {
                result: Err(error),
                _unread: None,
            });
            return;
        }

        let pending = link.request(req, cancel.clone());
        tokio::pin!(pending);
        let error = tokio::select! {
            biased;
            reply = &mut pending => {
                if matches!(reply, Err(NativeMcpFailure::Disconnected)) {
                    lifetime.cancel();
                }
                active.stop_progress();
                let _ = terminal.send(TerminalOutcome { result: reply, _unread: Some(active) });
                return;
            }
            _ = lifetime.cancelled() => NativeMcpFailure::Disconnected,
            _ = cancel.cancelled() => NativeMcpFailure::Cancelled,
            _ = tokio::time::sleep_until(deadline) => NativeMcpFailure::TimedOut,
        };

        active.stop_progress();
        cancel.cancel();
        let _ = terminal.send(TerminalOutcome {
            result: Err(error),
            _unread: None,
        });
        if tokio::time::timeout(CLEANUP_TIMEOUT, &mut pending)
            .await
            .is_err()
        {
            // The SDK retains its pending entry until settlement or EOF. If
            // it cannot settle, retire this connection before admitting more.
            lifetime.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_mcp::stdio_transport::NativeStdioTransport;
    use agent_client_protocol::Agent;
    use querymt_agent_kernel::agent::native_mcp::NativeMcpMethod;
    use serde_json::json;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn concurrent_operations_cross_on_the_wire() {
        let mut wire = Wire::connect().await;
        let first = wire.call(None);
        let first_frame = read_frame(&mut wire.frames).await;
        // Force an allocator regression while the first operation is still live.
        wire.driver.next_id.store(0, Ordering::Relaxed);
        assert!(matches!(
            call_result(wire.call(None)).await,
            Err(NativeMcpFailure::DuplicateOperation)
        ));
        let second = wire.call(None);
        let second_frame = read_frame(&mut wire.frames).await;
        for (frame, marker) in [(&second_frame, "second"), (&first_frame, "first")] {
            wire.reply(frame, json!({"marker": marker})).await;
        }
        for (caller, marker) in [(first, "first"), (second, "second")] {
            assert!(matches!(call_result(caller).await, Ok(value) if value["marker"] == marker));
        }
        assert_ne!(first_frame["id"], second_frame["id"]);
        assert_ne!(first_frame["id"], first_frame["params"]["requestId"]);
        assert_ne!(
            first_frame["params"]["requestId"],
            second_frame["params"]["requestId"]
        );
        assert_eq!(
            first_frame["params"]["params"],
            second_frame["params"]["params"]
        );
        let malformed = wire.call(None);
        let frame = read_frame(&mut wire.frames).await;
        wire.send(json!({"jsonrpc": "2.0", "id": frame["id"], "result": {}}))
            .await;
        assert!(matches!(
            call_result(malformed).await,
            Err(NativeMcpFailure::InvalidCarrier)
        ));
        wire.stop().await;
    }

    struct Wire {
        driver: Arc<NativeMcpDriver>,
        frames: tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        writer: tokio::io::WriteHalf<tokio::io::DuplexStream>,
        server: tokio::task::JoinHandle<()>,
    }

    impl Wire {
        async fn connect() -> Self {
            use querymt_agent_kernel::acp::protocol::{
                InitializeRequest, InitializeResponse, MessageMcpNotification,
            };
            let (client, server) = tokio::io::duplex(8192);
            let (server_read, server_write) = tokio::io::split(server);
            let (client_read, writer) = tokio::io::split(client);
            let (driver_tx, driver_rx) = oneshot::channel();
            let slot = Arc::new(std::sync::OnceLock::<Arc<NativeMcpDriver>>::new());
            let receiver = slot.clone();
            let reaper = slot.clone();
            let lifetime = CancellationToken::new();
            let (transport, channel, link) = NativeStdioTransport::new(lifetime.clone());
            let server = tokio::spawn(async move {
                let sdk = Agent
                    .v1()
                    .on_receive_notification(
                        async move |notif: MessageMcpNotification, _cx| {
                            receiver.get().unwrap().notification(notif);
                            Ok(())
                        },
                        agent_client_protocol::on_receive_notification!(),
                    )
                    .on_receive_request(
                        async |req: InitializeRequest, responder, _cx| {
                            responder.respond(InitializeResponse::new(req.protocol_version))
                        },
                        agent_client_protocol::on_receive_request!(),
                    )
                    .connect_with(channel, async move |cx| {
                        let driver =
                            Arc::new(NativeMcpDriver::new(Arc::new(link.bind(cx)), lifetime));
                        let _ = slot.set(driver.clone());
                        let _ = driver_tx.send(driver);
                        std::future::pending::<()>().await;
                        Ok(())
                    });
                tokio::select! {
                    _ = sdk => {},
                    _ = transport.run(server_read, server_write) => {},
                }
                if let Some(driver) = reaper.get() {
                    driver.shutdown().await;
                }
            });
            Self {
                driver: tokio::time::timeout(Duration::from_secs(2), driver_rx)
                    .await
                    .unwrap()
                    .unwrap(),
                frames: BufReader::new(client_read).lines(),
                writer,
                server,
            }
        }

        fn call(
            &self,
            progress: Option<ProgressSender>,
        ) -> tokio::task::JoinHandle<Result<Value, NativeMcpFailure>> {
            let driver = self.driver.clone();
            tokio::spawn(async move {
                driver
                    .request(
                        &McpServerAcpId::new("p7"),
                        NativeMcpOperation {
                            method: NativeMcpMethod::CallTool,
                            params: json!({"name":"read", "arguments": {}})
                                .as_object()
                                .unwrap()
                                .clone(),
                            attribution: None,
                            cancel: CancellationToken::new(),
                            progress,
                        },
                    )
                    .await
            })
        }

        async fn send(&mut self, frame: Value) {
            tokio::time::timeout(
                Duration::from_secs(2),
                self.writer.write_all(format!("{frame}\n").as_bytes()),
            )
            .await
            .unwrap()
            .unwrap();
        }

        async fn reply(&mut self, request: &Value, result: Value) {
            self.send(json!({"jsonrpc":"2.0", "id":request["id"], "result":{"result":result}}))
                .await;
        }

        async fn barrier(&mut self) {
            self.send(
                json!({"jsonrpc":"2.0", "id":"barrier", "method":"initialize",
                "params":{"protocolVersion":1}}),
            )
            .await;
            let response = read_frame(&mut self.frames).await;
            assert_eq!(response["id"], "barrier", "unexpected frame before barrier");
            assert!(response.get("result").is_some(), "{response}");
        }

        async fn stop(mut self) {
            self.writer.shutdown().await.unwrap();
            tokio::time::timeout(Duration::from_secs(3), self.driver.shutdown())
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(2), self.server)
                .await
                .expect("the connection must reap its transport without an external abort")
                .unwrap();
        }
    }

    fn progress_frame(call: &Value, progress: f64, message: &str) -> Value {
        let token = call["params"]["params"]["_meta"]["progressToken"].clone();
        json!({"jsonrpc":"2.0", "method":"mcp/message", "params":{
            "serverId":call["params"]["serverId"], "requestId":call["params"]["requestId"],
            "method":"notifications/progress",
            "params":{"progressToken":token,"progress":progress,"total":10,"message":message},
        }})
    }

    #[tokio::test]
    async fn interleaved_progress_stays_local() {
        let (mut a, mut b) = tokio::join!(Wire::connect(), Wire::connect());
        let (tx_a, rx_a) = tokio::sync::watch::channel(None);
        let (tx_b, rx_b) = tokio::sync::watch::channel(None);
        let ca = a.call(Some(tx_a.clone()));
        let cb = b.call(Some(tx_b.clone()));
        let fa = read_frame(&mut a.frames).await;
        let fb = read_frame(&mut b.frames).await;
        assert_eq!(fa["params"]["requestId"], fb["params"]["requestId"]);
        a.send(progress_frame(&fb, 9.0, "wrong connection")).await;
        a.send(progress_frame(&fa, 2.0, "a")).await;
        b.send(progress_frame(&fb, 3.0, "b")).await;
        a.send(progress_frame(&fa, 1.0, "regression")).await;
        let mut malformed = progress_frame(&fa, 8.0, "invalid metadata");
        malformed["params"]["params"]["_meta"] = json!([]);
        a.send(malformed).await;
        for (field, invalid) in [
            ("serverId", json!("other")),
            ("requestId", json!("other")),
            ("params", json!([])),
            ("method", json!("notifications/tools/list_changed")),
        ] {
            let mut bad = progress_frame(&fa, 8.0, "invalid");
            bad["params"][field] = invalid;
            a.send(bad).await;
        }
        a.barrier().await;
        b.barrier().await;
        assert_eq!(
            rx_a.borrow().as_ref().map(|p| p.progress),
            Some(2.0),
            "only matching live progress must reach the first call"
        );
        assert_eq!(
            rx_b.borrow().as_ref().and_then(|p| p.message.as_deref()),
            Some("b")
        );
        for (wire, frame, call) in [(&mut a, &fa, ca), (&mut b, &fb, cb)] {
            wire.reply(frame, json!({})).await;
            assert!(call_result(call).await.is_ok());
            wire.send(progress_frame(frame, 10.0, "late")).await;
            wire.barrier().await;
        }
        assert_eq!(rx_a.borrow().as_ref().map(|p| p.progress), Some(2.0));
        assert_eq!(rx_b.borrow().as_ref().map(|p| p.progress), Some(3.0));
        tokio::join!(a.stop(), b.stop());
    }

    #[tokio::test]
    async fn saturated_consumer_releases_capacity() {
        let mut wire = Wire::connect().await;
        let driver = wire.driver.clone();
        let server = McpServerAcpId::new("p7");
        let operation = |size| NativeMcpOperation {
            method: NativeMcpMethod::CallTool,
            params: json!({"name":"read", "arguments": {"text":"x".repeat(size)}})
                .as_object()
                .unwrap()
                .clone(),
            attribution: None,
            cancel: CancellationToken::new(),
            progress: None,
        };
        // Each request is larger than the duplex buffer. Do not start reading
        // until all the admitted operations and the excess attempt are polled.
        let first = operation(16 * 1024);
        let cancel_first = first.cancel.clone();
        let (progress, mut progress_closed) = watch::channel(None);
        let second = NativeMcpOperation {
            progress: Some(progress),
            ..operation(16 * 1024)
        };
        let mut calls: Vec<_> = [first, second]
            .into_iter()
            .chain((2..8).map(|_| operation(16 * 1024)))
            .map(|op| Box::pin(driver.request(&server, op)))
            .collect();
        use tokio::io::AsyncBufReadExt as _;
        assert!(futures_util::poll!(calls[0].as_mut()).is_pending());
        assert!(!wire.frames.get_mut().fill_buf().await.unwrap().is_empty());
        for call in &mut calls[1..] {
            assert!(futures_util::poll!(call.as_mut()).is_pending());
        }
        assert_overloaded(
            driver.request(&server, operation(0)),
            "excess work must fail immediately while the peer is not reading",
        )
        .await;
        cancel_first.cancel();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), calls.remove(0))
                .await
                .unwrap(),
            Err(NativeMcpFailure::Cancelled)
        ));
        assert_overloaded(
            driver.request(&server, operation(0)),
            "terminal cancellation must not reuse an unsettled write/response slot",
        )
        .await;
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        let first = read_frame(&mut wire.frames).await;
        let cancelled = read_frame(&mut wire.frames).await;
        assert_eq!(
            cancelled["method"], "$/cancel_request",
            "hop cancellation must not wait behind queued native data"
        );
        let outer_id = &cancelled["params"]["requestId"];
        assert_eq!(&first["id"], outer_id);
        let mut frames = Vec::new();
        for _ in &calls {
            frames.push(read_frame(&mut wire.frames).await);
        }
        let completed = frames
            .iter()
            .find(|frame| frame["params"]["requestId"] == "native-1")
            .unwrap();
        wire.reply(completed, json!({"retained":true})).await;
        wait_for_progress_close(&mut progress_closed).await;
        assert_overloaded(
            driver.request(&server, operation(0)),
            "an unread response must still occupy its slot",
        )
        .await;
        wire.send(json!({"jsonrpc":"2.0", "id":outer_id,
            "error":{"code":-32800,"message":"Cancelled"}}))
            .await;
        tokio::time::timeout(Duration::from_secs(2), async {
            while driver.active.slots.lock().unwrap().len() == 8 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_overloaded(
            driver.request(&server, operation(1024 * 1024)),
            "an oversized frame must fail before entering the write queue",
        )
        .await;
        let call = wire.call(None);
        let next = read_frame(&mut wire.frames).await;
        assert_eq!(next["params"]["params"]["arguments"], json!({}));
        wire.reply(&next, json!({})).await;
        assert!(call_result(call).await.is_ok());
        drop(calls);
        wire.stop().await;
    }

    #[tokio::test]
    async fn disconnect_interrupts_pending_work() {
        let (mut lost, mut surviving) = tokio::join!(Wire::connect(), Wire::connect());
        let caller = lost.call(None);
        let sibling = lost.call(None);
        let survivor = surviving.call(None);
        read_frame(&mut lost.frames).await;
        read_frame(&mut lost.frames).await;
        let other = read_frame(&mut surviving.frames).await;
        lost.writer.shutdown().await.unwrap();
        for call in [caller, sibling] {
            assert!(matches!(
                call_result(call).await,
                Err(NativeMcpFailure::Disconnected)
            ));
        }
        assert!(
            lost.driver.lifetime.is_cancelled(),
            "EOF must revoke the operation namespace"
        );
        tokio::time::timeout(Duration::from_secs(2), lost.driver.shutdown())
            .await
            .unwrap();
        assert!(lost.driver.active.slots.lock().unwrap().is_empty());
        surviving.reply(&other, json!({"marker":"other"})).await;
        let result = call_result(survivor).await;
        assert!(matches!(result, Ok(value) if value["marker"] == "other"));
        tokio::join!(lost.stop(), surviving.stop());
    }

    #[tokio::test]
    async fn no_live_request_to_cancel() {
        let mut wire = Wire::connect().await;
        let driver = wire.driver.clone();
        let server = McpServerAcpId::new("p7");
        let cancel = CancellationToken::new();
        let op = |progress| NativeMcpOperation {
            method: NativeMcpMethod::CallTool,
            params: serde_json::Map::new(),
            attribution: None,
            cancel: cancel.clone(),
            progress,
        };
        let unsent = driver.request(&server, op(None));
        tokio::pin!(unsent);
        assert!(futures_util::poll!(unsent.as_mut()).is_pending());
        cancel.cancel();
        assert!(matches!(unsent.await, Err(NativeMcpFailure::Cancelled)));
        wire.barrier().await;

        let cancel = CancellationToken::new();
        let (progress, mut closed) = watch::channel(None);
        let completed = driver.request(
            &server,
            NativeMcpOperation {
                cancel: cancel.clone(),
                ..op(Some(progress))
            },
        );
        tokio::pin!(completed);
        assert!(futures_util::poll!(completed.as_mut()).is_pending());
        let request = read_frame(&mut wire.frames).await;
        wire.reply(&request, json!({"marker":"completed"})).await;
        wait_for_progress_close(&mut closed).await;
        cancel.cancel();
        assert!(matches!(completed.await, Ok(value) if value["marker"] == "completed"));
        wire.barrier().await;
        wire.stop().await;
    }

    #[tokio::test]
    async fn no_live_request_to_cancel_after_enqueue() {
        let mut wire = Wire::connect().await;
        let driver = wire.driver.clone();
        let server = McpServerAcpId::new("p7");
        let op = |size| NativeMcpOperation {
            method: NativeMcpMethod::CallTool,
            params: serde_json::Map::from_iter([("text".into(), json!("x".repeat(size)))]),
            attribution: None,
            cancel: CancellationToken::new(),
            progress: None,
        };
        let first = driver.request(&server, op(18 * 1024));
        tokio::pin!(first);
        assert!(futures_util::poll!(first.as_mut()).is_pending());
        // Observe bytes without draining them. The first request cannot finish
        // writing, so the second request has no route to the physical writer.
        use tokio::io::AsyncBufReadExt as _;
        assert!(!wire.frames.get_mut().fill_buf().await.unwrap().is_empty());
        let op = op(0);
        let cancel = op.cancel.clone();
        let queued = driver.request(&server, op);
        tokio::pin!(queued);
        assert!(futures_util::poll!(queued.as_mut()).is_pending());
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        // Wake the writer first, then cancel before either task runs. The
        // writer must observe withdrawal without waiting for the worker.
        use tokio::io::AsyncReadExt as _;
        let mut prefix = vec![0; 16 * 1024];
        wire.frames.get_mut().read_exact(&mut prefix).await.unwrap();
        cancel.cancel();
        assert!(matches!(queued.await, Err(NativeMcpFailure::Cancelled)));
        wire.frames
            .get_mut()
            .read_until(b'\n', &mut prefix)
            .await
            .unwrap();
        let written = serde_json::from_slice(&prefix).unwrap();
        wire.reply(&written, json!({})).await;
        assert!(first.await.is_ok());
        wire.barrier().await;
        wire.stop().await;
    }

    #[tokio::test]
    async fn saturated_consumer_releases_capacity_after_oversized_input() {
        let mut wire = Wire::connect().await;
        let caller = wire.call(None);
        read_frame(&mut wire.frames).await;
        // A peer need not terminate the line or close its half of the duplex
        // connection before the physical input budget takes effect.
        let bytes = vec![b' '; 3 * 1024 * 1024];
        let write = tokio::time::timeout(Duration::from_secs(2), wire.writer.write_all(&bytes))
            .await
            .expect("an oversized line must not stall the transport");
        assert_eq!(write.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        assert!(matches!(
            call_result(caller).await,
            Err(NativeMcpFailure::Disconnected)
        ));
        assert!(matches!(
            call_result(wire.call(None)).await,
            Err(NativeMcpFailure::Disconnected)
        ));
        wire.stop().await;
    }

    #[tokio::test]
    async fn disconnect_interrupts_pending_work_after_cleanup_timeout() {
        let mut wire = Wire::connect().await;
        let driver = wire.driver.clone();
        let server = McpServerAcpId::new("p7");
        let cancel = CancellationToken::new();
        let call = driver.request(
            &server,
            NativeMcpOperation {
                method: NativeMcpMethod::CallTool,
                params: serde_json::Map::new(),
                attribution: None,
                cancel: cancel.clone(),
                progress: None,
            },
        );
        tokio::pin!(call);
        assert!(futures_util::poll!(call.as_mut()).is_pending());
        let request = read_frame(&mut wire.frames).await;
        cancel.cancel();
        assert!(matches!(call.await, Err(NativeMcpFailure::Cancelled)));
        let cancellation = read_frame(&mut wire.frames).await;
        assert_eq!(cancellation["method"], "$/cancel_request");
        assert_eq!(cancellation["params"]["requestId"], request["id"]);
        // Keep the peer open and silent: the driver's cleanup deadline, not
        // EOF from the peer or a test abort, must close the physical transport.
        tokio::time::timeout(Duration::from_secs(4), &mut wire.server)
            .await
            .expect("driver revocation must reap a silent peer's transport")
            .unwrap();
        assert!(wire.frames.next_line().await.unwrap().is_none());
        assert!(driver.active.slots.lock().unwrap().is_empty());
    }

    async fn assert_overloaded(
        request: impl Future<Output = Result<Value, NativeMcpFailure>>,
        assertion: &str,
    ) {
        tokio::pin!(request);
        assert!(
            matches!(
                futures_util::poll!(request.as_mut()),
                std::task::Poll::Ready(Err(NativeMcpFailure::Overloaded))
            ),
            "{assertion}"
        );
    }

    async fn wait_for_progress_close(receiver: &mut watch::Receiver<Option<NativeMcpProgress>>) {
        assert!(
            tokio::time::timeout(Duration::from_secs(2), receiver.changed())
                .await
                .unwrap()
                .is_err()
        );
    }

    async fn call_result(
        call: tokio::task::JoinHandle<Result<Value, NativeMcpFailure>>,
    ) -> Result<Value, NativeMcpFailure> {
        tokio::time::timeout(Duration::from_secs(2), call)
            .await
            .unwrap()
            .unwrap()
    }

    async fn read_frame<R: tokio::io::AsyncBufRead + Unpin>(
        lines: &mut tokio::io::Lines<R>,
    ) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }
}
