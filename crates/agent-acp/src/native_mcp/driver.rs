//! One outgoing MCP operation namespace per ACP connection.

use super::{decode_carrier, decode_reply, encode_request};
use agent_client_protocol::{Client, JsonRpcMessage, v1::ConnectionTo};
use querymt_agent_kernel::acp::protocol::{
    Error, McpRequestId, McpServerAcp, McpServerAcpId, MessageMcpNotification, MessageMcpRequest,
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
    registrations: Mutex<HashMap<McpServerAcpId, Registration>>,
}

struct Registration {
    name: String,
    lifetime: CancellationToken,
}

impl NativeMcpDriver {
    pub fn new(link: Arc<dyn NativeMcpLink>, lifetime: CancellationToken) -> Self {
        Self {
            link,
            lifetime,
            next_id: AtomicU64::new(0),
            progress_namespace: rand::random(),
            active: Arc::new(ActiveOperations::default()),
            registrations: Mutex::new(HashMap::new()),
        }
    }

    /// Record a validated setup's native identities as one batch. The edge must
    /// check setup policy and mixed-list constraints before admitting the batch.
    /// References are separate: omitting a server must not erase its identity.
    pub fn admit_registrations(&self, declarations: &[McpServerAcp]) -> Result<(), Error> {
        self.check_registration_batch(declarations, true)
    }

    fn check_registration_batch(
        &self,
        declarations: &[McpServerAcp],
        admit: bool,
    ) -> Result<(), Error> {
        let mut history = self
            .registrations
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if self.lifetime.is_cancelled() {
            return Err(Error::new(-32002, "Native MCP connection is unavailable"));
        }
        if declarations.len() > MAX_REGISTRATIONS {
            return Err(Error::new(-32004, "Native MCP registration limit exceeded"));
        }
        let mut batch = HashMap::new();
        let mut new_ids = 0;
        for declaration in declarations {
            let id = &declaration.server_id;
            let name = &declaration.name;
            if id.0.is_empty()
                || name.trim().is_empty()
                || id.0.len() > MAX_IDENTITY_BYTES
                || name.len() > MAX_IDENTITY_BYTES
            {
                return Err(
                    Error::invalid_params().data("Invalid native MCP registration identity")
                );
            }
            if batch.insert(id, name).is_some() {
                return Err(Error::invalid_params().data("Duplicate native MCP registration"));
            }
            match history.get(id) {
                Some(previous) if &previous.name != name => {
                    return Err(Error::invalid_params().data("Conflicting native MCP registration"));
                }
                Some(previous) if previous.lifetime.is_cancelled() => {
                    return Err(Error::new(-32002, "Native MCP registration is unavailable"));
                }
                None => new_ids += 1,
                _ => {}
            }
        }
        if history.len() + new_ids > MAX_REGISTRATIONS {
            return Err(Error::new(-32004, "Native MCP registration limit exceeded"));
        }
        if admit {
            for (id, name) in batch {
                if let Entry::Vacant(slot) = history.entry(id.clone()) {
                    slot.insert(Registration {
                        name: name.clone(),
                        lifetime: self.lifetime.child_token(),
                    });
                }
            }
        }
        Ok(())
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

    fn registration_token(&self, server: &McpServerAcpId) -> Option<CancellationToken> {
        self.registrations
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(server)
            .map(|registration| registration.lifetime.clone())
    }

    fn next_id(&self) -> Result<McpRequestId, NativeMcpFailure> {
        let id = self
            .next_id
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| NativeMcpFailure::Overloaded)?;
        Ok(McpRequestId::new(format!("native-{id}")))
    }
}

// Per connection: eight active operations, each with at most 1 MiB of JSON
// and 512 KiB of decoded media; pending work and unread outcomes keep a slot.
// Keep at most 128 historical identities, with up to 1 KiB per ID and name.
// Transport queues and raw frame limits are enforced at the edge separately.
const MAX_ACTIVE_OPERATIONS: usize = 8;
const MAX_NATIVE_PAYLOAD_BYTES: usize = 1024 * 1024;
const MAX_DECODED_MEDIA_BYTES: usize = 512 * 1024;
const MAX_REGISTRATIONS: usize = 128;
const MAX_IDENTITY_BYTES: usize = 1024;
const OPERATION_TIMEOUT: Duration = Duration::from_secs(60);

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

fn check_decoded_media_size(result: &Value) -> Result<(), NativeMcpFailure> {
    // Input requests are rejected independently of tool result conversion.
    if result
        .get("resultType")
        .is_some_and(|kind| kind != "complete")
    {
        return Ok(());
    }
    let mut remaining = MAX_DECODED_MEDIA_BYTES;
    for block in result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let encoded = match block.get("type").and_then(Value::as_str) {
            Some("image" | "audio") => block.get("data"),
            Some("resource") => block
                .get("resource")
                .and_then(|resource| resource.get("blob")),
            _ => None,
        };
        if let Some(encoded) = encoded.and_then(Value::as_str) {
            // Every non-padding base64 symbol contributes six bits. Count
            // without decoding or allocating; conversion validates the data.
            let symbols = encoded
                .trim_end_matches('=')
                .len()
                .max(encoded.len().saturating_sub(2));
            remaining = remaining
                .checked_sub(symbols / 4 * 3 + symbols % 4 * 3 / 4)
                .ok_or(NativeMcpFailure::Overloaded)?;
        }
    }
    Ok(())
}

type OperationKey = (McpServerAcpId, McpRequestId);
type ProgressSender = watch::Sender<Option<NativeMcpProgress>>;

struct ProgressState {
    token: String,
    sender: ProgressSender,
    last: Option<f64>,
}

struct ActiveSlot {
    progress: Option<ProgressState>,
    cancel: CancellationToken,
}

#[derive(Default)]
struct ActiveOperations {
    slots: Mutex<HashMap<OperationKey, ActiveSlot>>,
    workers: TaskTracker,
}

impl ActiveOperations {
    fn admit(
        self: &Arc<Self>,
        server: &McpServerAcpId,
        id: &McpRequestId,
        slot: ActiveSlot,
        lifetime: &CancellationToken,
        registration: &CancellationToken,
    ) -> Result<(ActiveOperation, TaskTrackerToken), NativeMcpFailure> {
        let key = (server.clone(), id.clone());
        let mut operations = self.slots.lock().unwrap_or_else(|err| err.into_inner());
        if lifetime.is_cancelled() {
            return Err(NativeMcpFailure::Disconnected);
        }
        if registration.is_cancelled() {
            return Err(registration_unavailable());
        }
        let full = operations.len() >= MAX_ACTIVE_OPERATIONS;
        match operations.entry(key.clone()) {
            Entry::Occupied(_) => Err(NativeMcpFailure::DuplicateOperation),
            Entry::Vacant(_) if full => Err(NativeMcpFailure::Overloaded),
            Entry::Vacant(entry) => {
                entry.insert(slot);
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
        let Some(slot) = operations.get_mut(&key) else {
            return;
        };
        let Some(state) = &mut slot.progress else {
            return;
        };
        if state.token != token
            || slot.cancel.is_cancelled()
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
        if let Some(slot) = operations.get_mut(&self.key) {
            slot.progress = None;
        }
    }

    fn retire_registration(&self, registration: &CancellationToken) {
        let operations = self
            .table
            .slots
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        registration.cancel();
        for (key, slot) in operations.iter() {
            if key.0 == self.key.0 && *key != self.key {
                // Withdraw queued frames without waiting for their workers to run.
                slot.cancel.cancel();
            }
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
    fn check_registrations(&self, declarations: &[McpServerAcp]) -> Result<(), Error> {
        self.check_registration_batch(declarations, false)
    }

    fn admit_registrations(&self, declarations: &[McpServerAcp]) -> Result<(), Error> {
        Self::admit_registrations(self, declarations)
    }

    fn registration_lifetime(&self, server: &McpServerAcpId) -> Option<CancellationToken> {
        self.registration_token(server)
            .map(|token| token.child_token())
    }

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
        let registration = self
            .registration_token(server)
            .ok_or(NativeMcpFailure::InvalidCarrier)?;
        let deadline = Instant::now() + OPERATION_TIMEOUT;
        let id = self.next_id()?;
        // The writer must observe cancellation and caller drop even if it
        // runs before the operation worker. Never cancel the parent token.
        let cancel = operation.cancel.child_token();
        let progress = operation.progress.take().map(|sender| ProgressState {
            token: format!("{:032x}:{}", self.progress_namespace, id.0),
            sender,
            last: None,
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
        let slot = ActiveSlot {
            progress,
            cancel: cancel.clone(),
        };
        let (active, worker) =
            self.active
                .admit(server, &id, slot, &self.lifetime, &registration)?;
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
            registration,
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
    registration: CancellationToken,
    cancel: CancellationToken,
    deadline: Instant,
    terminal: oneshot::Sender<TerminalOutcome>,
}

struct TerminalOutcome {
    result: Result<Value, NativeMcpFailure>,
    _unread: Option<ActiveOperation>,
}

fn registration_unavailable() -> NativeMcpFailure {
    NativeMcpFailure::Binding(
        querymt_agent_kernel::agent::native_mcp::NativeMcpBindingFailure {
            code: -32002,
            kind: querymt_agent_kernel::agent::native_mcp::NativeMcpBindingKind::Unavailable,
        },
    )
}

fn is_registration_unavailable(result: &Result<Value, NativeMcpFailure>) -> bool {
    matches!(result, Err(NativeMcpFailure::Binding(error)) if error.code == -32002)
}

impl OperationWait {
    async fn run(self, link: Arc<dyn NativeMcpLink>, req: MessageMcpRequest) {
        let Self {
            active,
            lifetime,
            registration,
            cancel,
            deadline,
            terminal,
        } = self;
        let before_start = if lifetime.is_cancelled() {
            Some(NativeMcpFailure::Disconnected)
        } else if registration.is_cancelled() {
            Some(registration_unavailable())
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

        let call_tool = req.method == "tools/call";
        let pending = link.request(req, cancel.clone());
        tokio::pin!(pending);
        let error = tokio::select! {
            biased;
            _ = registration.cancelled() => {
                if lifetime.is_cancelled() {
                    NativeMcpFailure::Disconnected
                } else {
                    registration_unavailable()
                }
            }
            reply = &mut pending => {
                active.stop_progress();
                if is_registration_unavailable(&reply) {
                    active.retire_registration(&registration);
                }
                if matches!(reply, Err(NativeMcpFailure::Disconnected)) {
                    lifetime.cancel();
                }
                let result = reply.and_then(|result| {
                    if call_tool {
                        // Preserve the rejection discriminator, not continuation data.
                        if result.get("resultType").is_some_and(|kind| kind == "input_required") {
                            return Ok(serde_json::json!({"resultType": "input_required"}));
                        }
                        check_decoded_media_size(&result)?;
                    }
                    Ok(result)
                });
                let _ = terminal.send(TerminalOutcome { result, _unread: Some(active) });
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
        // Stdio's SDK retains its pending entry until settlement or EOF. Keep
        // the slot charged, but never let a late reply affect live work.
        tokio::select! {
            biased;
            _ = lifetime.cancelled() => {},
            _ = &mut pending => {},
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
        held_responses: Arc<tokio::sync::Semaphore>,
    }

    impl Wire {
        async fn connect() -> Self {
            Self::connect_with_held_responses(false).await
        }

        async fn connect_with_held_responses(hold_responses: bool) -> Self {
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
            let held_responses = Arc::new(tokio::sync::Semaphore::new(0));
            let admitted = held_responses.clone();
            let server = tokio::spawn(async move {
                let held = Mutex::new(Vec::new());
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
                        async move |req: InitializeRequest, responder, _cx| {
                            if hold_responses {
                                held.lock().unwrap().push(responder);
                                admitted.add_permits(1);
                                Ok(())
                            } else {
                                responder.respond(InitializeResponse::new(req.protocol_version))
                            }
                        },
                        agent_client_protocol::on_receive_request!(),
                    )
                    .connect_with(channel, async move |cx| {
                        let driver =
                            Arc::new(NativeMcpDriver::new(Arc::new(link.bind(cx)), lifetime));
                        driver
                            .admit_registrations(&[McpServerAcp::new("project", "p7")])
                            .unwrap();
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
                held_responses,
            }
        }

        fn call(
            &self,
            progress: Option<ProgressSender>,
        ) -> tokio::task::JoinHandle<Result<Value, NativeMcpFailure>> {
            self.call_for("p7", progress)
        }

        fn call_for(
            &self,
            server: &'static str,
            progress: Option<ProgressSender>,
        ) -> tokio::task::JoinHandle<Result<Value, NativeMcpFailure>> {
            let driver = self.driver.clone();
            tokio::spawn(async move {
                driver
                    .request(
                        &McpServerAcpId::new(server),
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

    async fn list_project(wire: &mut Wire, tool: &str) {
        let discover = read_frame(&mut wire.frames).await;
        assert_eq!(discover["params"]["method"], "server/discover");
        wire.reply(
            &discover,
            json!({
                "supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}},
                "cacheScope": "private", "ttlMs": 60_000,
            }),
        )
        .await;
        let page = read_frame(&mut wire.frames).await;
        assert_eq!(page["params"]["method"], "tools/list");
        wire.reply(
            &page,
            json!({
                "tools": [{"name": tool, "inputSchema": {"type": "object"}}],
                "cacheScope": "private", "ttlMs": 60_000,
            }),
        )
        .await;
    }

    async fn setup_project(
        rig: &querymt_agent_kernel::test_utils::mcp_resume_rig::Rig,
        wire: &mut Wire,
        tool: &str,
    ) -> String {
        use querymt_agent_kernel::acp::protocol::{McpServer, NewSessionRequest};
        use querymt_agent_kernel::agent::native_mcp::NativeMcpScope;

        let scope = NativeMcpScope::new(wire.driver.clone(), wire.driver.lifetime.clone());
        let (setup, ()) = tokio::join!(
            rig.handle.new_session_scoped(
                NewSessionRequest::new(rig.dir())
                    .mcp_servers(vec![McpServer::Acp(McpServerAcp::new("project", "p7"))]),
                Some(&scope),
            ),
            list_project(wire, tool),
        );
        setup.unwrap().session_id.to_string()
    }

    #[tokio::test]
    async fn native_cancellation_races_completion() {
        use querymt_agent_core::events::AgentEventKind;
        use querymt_agent_core::protocol::CancelNotification;
        use querymt_agent_kernel::send_agent::SendAgent;
        use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;

        let rig = Rig::new(&[]).await;
        let mut wire = Wire::connect().await;
        let session = setup_project(&rig, &mut wire, "reader").await;
        let mut events = rig.handle.subscribe_events();
        rig.provider
            .call_next("cancelled-read", "reader", json!({}));
        let ((), ()) = tokio::join!(rig.prompt(&session, "read it"), async {
            let call = read_frame(&mut wire.frames).await;
            assert_eq!(call["params"]["method"], "tools/call");
            rig.handle
                .cancel(CancelNotification::new(session.clone()))
                .await
                .unwrap();
            let cancel = read_frame(&mut wire.frames).await;
            assert_eq!(cancel["method"], "$/cancel_request");
            assert_eq!(cancel["params"]["requestId"], call["id"]);
            assert_ne!(cancel["params"]["requestId"], call["params"]["requestId"]);
            let terminal = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let event = events.recv().await.unwrap();
                    if let AgentEventKind::ToolCallEnd {
                        result, is_error, ..
                    } = event.kind()
                    {
                        assert!(*is_error);
                        break result.clone();
                    }
                }
            })
            .await
            .expect("tool ends without a provider reply");
            assert!(terminal.contains("Cancelled by user"));
            wire.send(progress_frame(&call, 7.0, "late")).await;
            wire.send(json!({"jsonrpc": "2.0", "id":call["id"],
                "error":{"code":-32800,"message":"cancelled"}}))
                .await;
            wire.reply(
                &call,
                json!({"content":[{"type":"text","text":"late success"}]}),
            )
            .await;
            wire.barrier().await;
        });
        while let Ok(event) = events.try_recv() {
            assert!(!matches!(
                event.kind(),
                AgentEventKind::ToolCallProgress { .. } | AgentEventKind::ToolCallEnd { .. }
            ));
        }
        wire.stop().await;
    }

    #[tokio::test]
    async fn native_input_has_no_continuation() {
        use querymt_agent_core::events::AgentEventKind;
        use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;

        let rig = Rig::new(&[]).await;
        let mut wire = Wire::connect().await;
        let session = setup_project(&rig, &mut wire, "reader").await;
        for (index, input_requests) in [Some(json!({"question": {"type":"elicitation"}})), None]
            .into_iter()
            .enumerate()
        {
            let id = format!("read-{index}");
            let mut events = rig.handle.subscribe_events();
            rig.provider.call_next(&id, "reader", json!({}));
            let ((), ()) = tokio::join!(rig.prompt(&session, "read it"), async {
                let call = read_frame(&mut wire.frames).await;
                assert_eq!(call["params"]["method"], "tools/call");
                assert!(call["params"]["params"].get("inputResponses").is_none());
                assert_eq!(
                    call["params"]["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"],
                    json!({})
                );
                let mut result = json!({"resultType":"input_required","requestState":{"marker":"opaque-input-state"}});
                if let Some(requests) = input_requests {
                    result["inputRequests"] = requests;
                }
                wire.reply(&call, result).await;
                let terminal = tokio::time::timeout(Duration::from_secs(2), async {
                    loop {
                        let event = events.recv().await.unwrap();
                        assert!(!format!("{:?}", event.kind()).contains("opaque-input-state"));
                        assert!(!matches!(
                            event.kind(),
                            AgentEventKind::ElicitationRequested { .. }
                                | AgentEventKind::PermissionRequested { .. }
                        ));
                        if let AgentEventKind::ToolCallEnd {
                            result, is_error, ..
                        } = event.kind()
                        {
                            assert!(*is_error);
                            break result.clone();
                        }
                    }
                })
                .await
                .expect("input-required tool must end without prompting");
                assert!(terminal.contains("additional input"), "{terminal}");
                wire.send(progress_frame(&call, 8.0, "late")).await;
                wire.reply(
                    &call,
                    json!({"content":[{"type":"text","text":"late success"}]}),
                )
                .await;
                wire.barrier().await;
            });
            while let Ok(event) = events.try_recv() {
                assert!(!matches!(
                    event.kind(),
                    AgentEventKind::ToolCallProgress { .. } | AgentEventKind::ToolCallEnd { .. }
                ));
            }
            let seen = rig.provider.seen.lock();
            let results = &seen.last().unwrap().tool_results;
            let result = results.iter().find(|result| result.call_id == id).unwrap();
            assert!(result.is_error);
            assert_eq!(result.parts.len(), 1);
            let text = result.parts[0].as_text().unwrap();
            assert!(text.contains("additional input"), "{text}");
            assert!(!text.contains("opaque-input-state"));
        }

        // The operation port must discard the payload, not just hide it from the model.
        let driver = wire.driver.clone();
        let server = McpServerAcpId::new("p7");
        let (result, ()) = tokio::join!(
            driver.request(
                &server,
                NativeMcpOperation {
                    method: NativeMcpMethod::CallTool,
                    params: serde_json::Map::new(),
                    attribution: None,
                    cancel: CancellationToken::new(),
                    progress: None,
                }
            ),
            async {
                let call = read_frame(&mut wire.frames).await;
                wire.reply(
                    &call,
                    json!({"resultType":"input_required","requestState":"opaque-input-state"}),
                )
                .await;
            }
        );
        assert!(
            matches!(result, Ok(value) if value == json!({"resultType":"input_required"})),
            "opaque input payload must not cross the port"
        );
        wire.stop().await;
    }

    #[tokio::test]
    async fn transport_secrets_stay_private() {
        use crate::shared::{AcpLiveEventTranslator, replay_agent_events_to_session_notifications};
        use querymt_agent_core::events::{AgentEvent, AgentEventKind};
        use querymt_agent_core::protocol::{ExtRequest, McpServer, NewSessionRequest};
        use querymt_agent_kernel::agent::native_mcp::NativeMcpScope;
        use querymt_agent_kernel::send_agent::SendAgent;
        use querymt_agent_kernel::session::load_session_snapshot;
        use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;

        #[derive(Clone, Default)]
        struct TraceOutput(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for TraceOutput {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let output = TraceOutput::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
            .with_ansi(false)
            .with_writer({
                let output = output.clone();
                move || output.clone()
            })
            .finish();
        let _capture = tracing::subscriber::set_default(subscriber);

        const SERVER: &str = "private-registration-marker";
        const DECLARATION: &str = "private-declaration-marker";
        const CARRIER: &str = "private-carrier-marker";
        const ERROR: &str = "private-error-marker";
        const STATE: &str = "private-state-marker";
        let rig = Rig::new(&[]).await;
        let mut events = rig.handle.subscribe_events();
        let mut wire = Wire::connect().await;
        let scope = NativeMcpScope::new(wire.driver.clone(), wire.driver.lifetime.clone());
        let declaration: McpServer = serde_json::from_value(json!({
            "type":"acp", "name":"broken", "serverId":SERVER, "_meta":{"secret":DECLARATION}
        }))
        .unwrap();
        let request = NewSessionRequest::new(rig.dir()).mcp_servers(vec![
            declaration,
            McpServer::Acp(McpServerAcp::new("project", "p7")),
        ]);
        let (response, ()) = tokio::join!(
            rig.handle.new_session_scoped(request, Some(&scope)),
            async {
                let failed = read_frame(&mut wire.frames).await;
                assert_eq!(failed["params"]["serverId"], SERVER);
                wire.send(json!({"jsonrpc":"2.0", "id":failed["id"], "error":{
                    "code":-32603, "message":ERROR, "data": {"token":ERROR}
                }}))
                .await;
                list_project(&mut wire, "reader").await;
            }
        );
        let response = response.unwrap();
        let response_value = json!(response);
        assert_eq!(
            response_value["_meta"]["querymt"]["skippedMcpServers"][0]["server_name"],
            "broken"
        );
        let session = response.session_id.to_string();
        for (id, carrier) in [
            (
                "inner-error",
                json!({"_meta": {"secret": CARRIER}, "error": {
                    "code": -32000, "message": "Provider could not read the file", "data": {"secret": ERROR}
                }}),
            ),
            (
                "input",
                json!({"_meta": {"secret": CARRIER}, "result": {
                    "resultType": "input_required", "requestState": {"credential":STATE}
                }}),
            ),
        ] {
            rig.provider.call_next(id, "reader", json!({}));
            let ((), ()) = tokio::join!(rig.prompt(&session, "read it"), async {
                let call = read_frame(&mut wire.frames).await;
                assert_eq!(call["params"]["method"], "tools/call");
                wire.send(json!({"jsonrpc":"2.0", "id":call["id"], "result":carrier}))
                    .await;
            });
        }
        let mut translate = AcpLiveEventTranslator::default();
        let mut notifications = Vec::new();
        let mut skipped = false;
        for event in std::iter::from_fn(|| events.try_recv().ok()) {
            skipped |= matches!(event.kind(), AgentEventKind::McpServerAuthRequired { server_name, .. } if server_name == "broken");
            notifications.extend(translate.translate_updates(&event));
        }
        assert!(skipped, "expected the skipped-server notice");
        let storage = &rig.config.storage;
        let stored = storage
            .event_journal()
            .load_session_stream(&session, None, None)
            .await
            .unwrap();
        let stored_value = json!(stored);
        let configured = stored
            .iter()
            .find_map(|event| match &event.kind {
                AgentEventKind::SessionConfigured { mcp_servers, .. } => Some(json!(mcp_servers)),
                _ => None,
            })
            .expect("a durable configured-server record");
        assert!(
            configured
                .as_array()
                .unwrap()
                .contains(&json!({"name":"project", "transport":"acp"}))
        );
        let replay = replay_agent_events_to_session_notifications(
            &session,
            stored.into_iter().map(AgentEvent::from),
        );
        let snapshot = load_session_snapshot(&rig.handle, storage.view_store().unwrap(), &session)
            .await
            .unwrap();
        let params = serde_json::value::to_raw_value(&json!({"sessionId": session})).unwrap();
        let inventory = rig
            .handle
            .ext_method(ExtRequest::new("querymt/session/tools", Arc::from(params)))
            .await
            .unwrap();
        let requests = {
            let seen = rig.provider.seen.lock();
            format!(
                "{:?}",
                seen.iter()
                    .flat_map(|request| &request.tool_results)
                    .collect::<Vec<_>>()
            )
        };
        assert!(requests.contains("returned error -32000: Provider could not read the file"));
        assert!(requests.contains("additional input"));
        wire.stop().await;
        let traces = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
        assert!(!traces.is_empty(), "trace capture must be active");
        for (surface, collected) in [
            ("setup", response_value.to_string()),
            ("updates", json!(notifications).to_string()),
            ("journal", stored_value.to_string()),
            ("replay", json!(replay).to_string()),
            ("snapshot", json!(snapshot).to_string()),
            ("inventory", json!(inventory).to_string()),
            ("model", requests),
            ("traces", traces),
        ] {
            for marker in [SERVER, DECLARATION, CARRIER, ERROR, STATE] {
                assert!(!collected.contains(marker), "{surface} exposed {marker}");
            }
        }
    }

    #[tokio::test]
    async fn native_failures_report_only_safe_diagnostics() {
        use querymt_agent_core::events::AgentEventKind;
        use querymt_agent_kernel::acp::protocol::{ContentBlock, PromptRequest, TextContent};
        use querymt_agent_kernel::send_agent::SendAgent;
        use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;

        let rig = Rig::new(&[]).await;
        let mut wire = Wire::connect().await;
        let session = setup_project(&rig, &mut wire, "reader").await;
        for (case, expected) in [
            (
                "inner",
                "Native MCP provider 'project' returned error -32021: provider detail",
            ),
            ("overload", "Native MCP provider is overloaded"),
            ("transport", "Native MCP request failed"),
            (
                "timeout",
                "Stopped waiting for the native MCP provider after 60 seconds; the action may still be running",
            ),
        ] {
            let mut events = rig.handle.subscribe_events();
            rig.provider.call_next(case, "reader", json!({}));
            let prompt = PromptRequest::new(
                session.clone(),
                vec![ContentBlock::Text(TextContent::new("read it"))],
            );
            let (response, ()) = tokio::join!(
                tokio::time::timeout(Duration::from_secs(90), rig.handle.prompt(prompt)),
                async {
                    let call = read_frame(&mut wire.frames).await;
                    assert_eq!(call["params"]["method"], "tools/call");
                    match case {
                        "inner" => wire.send(json!({"jsonrpc": "2.0", "id": call["id"], "result": {
                            "error": {"code": -32021,
                                "message": format!("provider detail\u{001b}{}private-tail", "x".repeat(500)),
                                "data": {"requestState": "private-state", "detail": "private-data"}},
                            "_meta": {"vendor/carrier": "private-carrier"}
                        }})).await,
                        "overload" | "transport" => wire.send(json!({"jsonrpc": "2.0", "id": call["id"],
                            "error": {"code": if case == "overload" { -32004 } else { -32603 },
                                "message": "private-transport", "data": "private-data"}
                        })).await,
                        "timeout" => {
                            tokio::time::pause();
                            tokio::time::advance(Duration::from_secs(60) + Duration::from_millis(1)).await;
                            tokio::time::resume();
                            let cancel = read_frame(&mut wire.frames).await;
                            assert_eq!(cancel["method"], "$/cancel_request");
                            assert_eq!(cancel["params"]["requestId"], call["id"]);
                            // The time jump also expires the catalog before the next model step.
                            list_project(&mut wire, "reader").await;
                        }
                        _ => unreachable!(),
                    }
                }
            );
            response.unwrap().unwrap();
            let terminal = loop {
                let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
                    .await
                    .unwrap()
                    .unwrap();
                if let AgentEventKind::ToolCallEnd {
                    result, is_error, ..
                } = event.kind()
                {
                    assert!(*is_error);
                    break result.clone();
                }
            };
            assert!(terminal.contains(expected), "{case}: {terminal}");
            assert!(terminal.chars().count() < 350, "{terminal}");
            assert!(!terminal.contains("private-"), "{terminal}");
            assert!(!terminal.contains('\u{001b}'));
            let seen = rig.provider.seen.lock();
            let mut results = seen
                .last()
                .unwrap()
                .tool_results
                .iter()
                .filter(|result| result.call_id == case);
            let result = results
                .next()
                .expect("model receives the terminal diagnostic");
            assert!(results.next().is_none());
            assert!(result.is_error);
            assert_eq!(result.parts[0].as_text(), Some(terminal.as_str()));
        }
        wire.stop().await;
    }

    #[tokio::test]
    async fn native_execution_failure_after_progress() {
        use crate::shared::{AcpLiveEventTranslator, translate_replay_event_to_updates};
        use querymt_agent_core::events::AgentEventKind;
        use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;

        let rig = Rig::new(&[]).await;
        let mut wire = Wire::connect().await;
        let session = setup_project(&rig, &mut wire, "reader").await;
        let mut events = rig.handle.subscribe_events();
        rig.provider.call_next("read-one", "reader", json!({}));
        let ((), (progress, terminal)) = tokio::join!(rig.prompt(&session, "read it"), async {
            let call = read_frame(&mut wire.frames).await;
            assert_eq!(call["params"]["method"], "tools/call");
            assert!(call["params"]["params"]["_meta"]["progressToken"].is_string());
            wire.send(progress_frame(&call, 3.0, "reading")).await;
            let progress = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let event = events.recv().await.unwrap();
                    if matches!(event.kind(), AgentEventKind::ToolCallProgress { .. }) {
                        break event;
                    }
                }
            })
            .await
            .expect("matching native progress must reach the active tool");
            wire.send(progress_frame(&call, 4.0, "coalesced")).await;
            wire.reply(
                &call,
                json!({"resultType": "complete", "isError": true,
                       "content": [{"type": "text", "text": "unavailable"}]}),
            )
            .await;
            wire.send(progress_frame(&call, 10.0, "late")).await;
            wire.barrier().await;
            let terminal = loop {
                let event = events.recv().await.unwrap();
                assert!(!matches!(
                    event.kind(),
                    AgentEventKind::ToolCallProgress { .. }
                ));
                if matches!(event.kind(), AgentEventKind::ToolCallEnd { .. }) {
                    break event;
                }
            };
            (progress, terminal)
        });
        let mut translate = AcpLiveEventTranslator::default();
        let live = json!(translate.translate_updates(&progress));
        assert_eq!(live[0]["status"], "in_progress");
        assert_eq!(live[0]["content"][0]["content"]["text"], "reading (30%)");
        assert!(translate_replay_event_to_updates(&progress).is_empty());
        let live = json!(translate.translate_updates(&terminal));
        assert_eq!(live.as_array().unwrap().len(), 1);
        assert_eq!(live[0]["status"], "failed");
        tokio::time::pause();
        tokio::time::advance(Duration::from_millis(300)).await;
        tokio::time::resume();
        while let Ok(event) = events.try_recv() {
            assert!(!matches!(
                event.kind(),
                AgentEventKind::ToolCallProgress { .. } | AgentEventKind::ToolCallEnd { .. }
            ));
        }
        {
            let seen = rig.provider.seen.lock();
            let results = &seen.last().unwrap().tool_results;
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].call_id, "read-one");
            assert!(results[0].is_error);
            assert_eq!(results[0].parts[0].as_text(), Some("unavailable"));
        }
        wire.stop().await;
    }

    #[tokio::test]
    async fn unsolicited_refresh_is_ignored() {
        let rig = querymt_agent_kernel::test_utils::mcp_resume_rig::Rig::new(&[]).await;
        let mut wire = Wire::connect().await;
        let id = setup_project(&rig, &mut wire, "original").await;
        rig.provider
            .call_next("original-call", "original", json!({}));
        tokio::join!(rig.prompt(&id, "call the tool"), async {
            let call = read_frame(&mut wire.frames).await;
            assert_eq!(call["params"]["method"], "tools/call");
            assert_eq!(call["params"]["params"]["name"], "original");
            wire.send(
                json!({"jsonrpc": "2.0", "method": "mcp/message", "params": {
                    "serverId": "p7", "requestId": call["params"]["requestId"],
                    "method": "notifications/tools/list_changed", "params": {},
                }}),
            )
            .await;
            wire.barrier().await;
            wire.reply(
                &call,
                json!({"content": [{"type": "text", "text": "original result"}]}),
            )
            .await;
            wire.barrier().await;
        });
        let offered = rig.offered(&id).await;
        assert!(offered.iter().any(|name| name == "original"));

        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(61)).await;
        tokio::time::resume();
        let (offered, ()) = tokio::join!(rig.offered(&id), list_project(&mut wire, "replacement"));
        assert!(offered.iter().any(|name| name == "replacement"));
        assert!(!offered.iter().any(|name| name == "original"));
        wire.stop().await;
    }

    #[tokio::test]
    async fn shared_registration_survives_one_omission() {
        use querymt_agent_kernel::acp::protocol::{
            McpServer, NewSessionRequest, ResumeSessionRequest,
        };
        use querymt_agent_kernel::agent::native_mcp::NativeMcpScope;
        use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;

        let rig = Rig::new(&[]).await;
        let mut wire = Wire::connect().await;
        let a = setup_project(&rig, &mut wire, "shared_tool").await;
        let b = setup_project(&rig, &mut wire, "shared_tool").await;
        let scope = NativeMcpScope::new(wire.driver.clone(), wire.driver.lifetime.clone());
        for (omitted, surviving) in [(&a, Some(&b)), (&b, None)] {
            rig.handle
                .resume_session_scoped(
                    ResumeSessionRequest::new(omitted.clone(), rig.dir()),
                    Some(&scope),
                )
                .await
                .unwrap();
            assert!(
                !rig.offered(omitted)
                    .await
                    .iter()
                    .any(|name| name == "shared_tool")
            );
            if let Some(surviving) = surviving {
                rig.provider.call_next("survived", "shared_tool", json!({}));
                tokio::join!(
                    rig.prompt(surviving, "call the remaining provider"),
                    async {
                        let call = read_frame(&mut wire.frames).await;
                        assert_eq!(call["params"]["params"]["name"], "shared_tool");
                        wire.reply(&call, json!({"content": []})).await;
                    }
                );
            }
        }
        let error = rig
            .handle
            .new_session_scoped(
                NewSessionRequest::new(rig.dir())
                    .mcp_servers(vec![McpServer::Acp(McpServerAcp::new("rebound", "p7"))]),
                Some(&scope),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
        wire.barrier().await;
        wire.stop().await;
    }

    #[tokio::test]
    async fn registration_becomes_unavailable() {
        let rig = querymt_agent_kernel::test_utils::mcp_resume_rig::Rig::new(&[]).await;
        let mut wire = Wire::connect().await;
        let a = setup_project(&rig, &mut wire, "shared_tool").await;
        let b = setup_project(&rig, &mut wire, "shared_tool").await;
        wire.driver
            .admit_registrations(&[McpServerAcp::new("other", "p8")])
            .unwrap();
        let sibling = wire.call(None);
        let sibling_frame = read_frame(&mut wire.frames).await;
        let same_channel = wire.call_for("p8", None);
        let other_frame = read_frame(&mut wire.frames).await;

        let mut events = rig.config.subscribe_events();
        rig.provider.call_next("retire", "shared_tool", json!({}));
        tokio::join!(rig.prompt(&a, "retire the provider"), async {
            let call = read_frame(&mut wire.frames).await;
            assert_eq!(call["params"]["params"]["name"], "shared_tool");
            wire.send(json!({"jsonrpc": "2.0", "id": call["id"],
                "error": {"code": -32002, "message": "registration released"},
            }))
            .await;
        });
        assert!(
            !rig.offered(&b)
                .await
                .iter()
                .any(|name| name == "shared_tool"),
            "a release must revoke the second actor's live catalog without a refresh"
        );
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let event = events.recv().await.unwrap();
                if event.session_id() == b
                    && matches!(
                        event.kind(),
                        querymt_agent_core::events::AgentEventKind::ToolsChanged
                    )
                {
                    break;
                }
            }
        })
        .await
        .expect("registration loss must notify the idle session");
        let cancel = read_frame(&mut wire.frames).await;
        assert_eq!(cancel["method"], "$/cancel_request");
        assert_eq!(cancel["params"]["requestId"], sibling_frame["id"]);
        wire.send(json!({"jsonrpc": "2.0", "id": sibling_frame["id"],
            "error": {"code": -32800, "message": "cancelled"},
        }))
        .await;
        assert!(
            matches!(call_result(sibling).await, Err(NativeMcpFailure::Binding(error)) if error.code == -32002)
        );
        assert!(
            matches!(call_result(wire.call(None)).await, Err(NativeMcpFailure::Binding(error)) if error.code == -32002)
        );
        assert!(
            wire.driver
                .admit_registrations(&[McpServerAcp::new("project", "p7")])
                .is_err()
        );
        assert!(
            wire.driver
                .admit_registrations(&[McpServerAcp::new("rebound", "p7")])
                .is_err()
        );
        wire.reply(&other_frame, json!({"other": true})).await;
        assert!(matches!(call_result(same_channel).await, Ok(value) if value["other"] == true));
        wire.barrier().await;

        let mut reconnected = Wire::connect().await;
        let c = setup_project(&rig, &mut reconnected, "shared_tool").await;
        assert!(
            rig.offered(&c)
                .await
                .iter()
                .any(|name| name == "shared_tool")
        );
        tokio::join!(wire.stop(), reconnected.stop());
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
    async fn saturated_consumer_releases_capacity_with_deferred_sdk_responses() {
        let mut wire = Wire::connect_with_held_responses(true).await;
        let caller = wire.call(None);
        let request = read_frame(&mut wire.frames).await;
        for id in 0..16 {
            wire.send(json!({"jsonrpc":"2.0", "id": format!("held-{id}"),
                "method":"initialize", "params":{"protocolVersion":1}}))
                .await;
            tokio::time::timeout(Duration::from_secs(2), wire.held_responses.acquire())
                .await
                .expect("the request within budget must reach the handler")
                .unwrap()
                .forget();
        }
        wire.reply(&request, json!({})).await;
        assert!(
            call_result(caller).await.is_ok(),
            "deferred handlers must not block native replies"
        );
        let caller = wire.call(None);
        read_frame(&mut wire.frames).await;
        wire.send(
            json!({"jsonrpc":"2.0", "id":"excess", "method":"initialize",
            "params":{"protocolVersion":1}}),
        )
        .await;
        assert!(
            matches!(
                tokio::time::timeout(Duration::from_secs(2), caller).await,
                Ok(Ok(Err(NativeMcpFailure::Disconnected)))
            ),
            "requests retained by SDK handlers must exhaust admission even with empty writer queues"
        );
        wire.stop().await;
    }

    #[tokio::test]
    async fn saturated_consumer_releases_capacity_without_an_admitted_registration() {
        let mut wire = Wire::connect().await;
        let driver = wire.driver.clone();
        let server = McpServerAcpId::new("unknown");
        let request = driver.request(
            &server,
            NativeMcpOperation {
                method: NativeMcpMethod::Discover,
                params: Default::default(),
                attribution: None,
                cancel: CancellationToken::new(),
                progress: None,
            },
        );
        tokio::pin!(request);
        assert!(
            matches!(
                futures_util::poll!(request),
                std::task::Poll::Ready(Err(NativeMcpFailure::InvalidCarrier))
            ),
            "an unregistered ID must not take an operation slot or start on the wire"
        );
        wire.barrier().await;
        wire.stop().await;
    }

    #[tokio::test]
    async fn saturated_consumer_releases_capacity_without_evicting_registration_history() {
        let wire = Wire::connect().await;
        let admit = |declarations: &[McpServerAcp]| wire.driver.admit_registrations(declarations);
        let spare = McpServerAcp::new("spare", "spare-id");
        let conflict = McpServerAcp::new("different", "p7");
        let original = McpServerAcp::new("project", "p7");
        assert_eq!(
            i32::from(admit(&[spare.clone(), conflict.clone()]).unwrap_err().code),
            -32602
        );
        assert_eq!(
            i32::from(admit(&[spare.clone(), spare]).unwrap_err().code),
            -32602
        );
        // Failed admissions must not spend any of the historical slots.
        let remaining: Vec<_> = (1..128)
            .map(|index| McpServerAcp::new(format!("server-{index}"), format!("id-{index}")))
            .collect();
        admit(&remaining).unwrap();
        admit(std::slice::from_ref(&original)).unwrap();
        let excess = McpServerAcp::new("excess", "excess-id");
        assert_eq!(i32::from(admit(&[excess]).unwrap_err().code), -32004);
        assert_eq!(
            i32::from(admit(std::slice::from_ref(&conflict)).unwrap_err().code),
            -32602
        );
        wire.stop().await;
        let other = Wire::connect().await;
        other
            .driver
            .admit_registrations(&[McpServerAcp::new("different", "id-1")])
            .unwrap();
        other.stop().await;
    }

    #[tokio::test]
    async fn saturated_consumer_releases_capacity_after_oversized_decoded_media() {
        let mut wire = Wire::connect().await;
        let caller = wire.call(None);
        let request = read_frame(&mut wire.frames).await;
        let blob = "AAAA".repeat(128 * 1024);
        wire.reply(&request, json!({"content":[
            {"type":"image", "mimeType":"image/png", "data": &blob},
            {"type":"resource", "resource":{"uri":"file:///media", "blob": &blob[..blob.len() / 2]}},
        ]})).await;
        assert!(
            matches!(call_result(caller).await, Err(NativeMcpFailure::Overloaded)),
            "aggregate decoded media above 512 KiB must fail inside the 1 MiB JSON budget"
        );
        let caller = wire.call(None);
        let request = read_frame(&mut wire.frames).await;
        wire.reply(
            &request,
            json!({"content": [
                {"type":"audio", "mimeType":"audio/wav", "data": blob},
            ]}),
        )
        .await;
        assert!(call_result(caller).await.is_ok());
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

    #[tokio::test(start_paused = true)]
    async fn unanswered_native_cancellation_leaves_sdk_stdio_usable() {
        exercise_unanswered_native_stdio(false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn unanswered_native_timeout_leaves_sdk_stdio_usable() {
        exercise_unanswered_native_stdio(true).await;
    }

    async fn exercise_unanswered_native_stdio(time_out: bool) {
        let mut wire = Wire::connect().await;
        let driver = wire.driver.clone();
        let server = McpServerAcpId::new("p7");
        let cancel = CancellationToken::new();
        let operation = || NativeMcpOperation {
            method: NativeMcpMethod::CallTool,
            params: serde_json::Map::new(),
            attribution: None,
            cancel: CancellationToken::new(),
            progress: None,
        };
        let (progress, mut progress_rx) = watch::channel(None);
        let call = driver.request(
            &server,
            NativeMcpOperation {
                cancel: cancel.clone(),
                progress: Some(progress),
                ..operation()
            },
        );
        tokio::pin!(call);
        assert!(futures_util::poll!(call.as_mut()).is_pending());
        let request = read_frame(&mut wire.frames).await;
        if time_out {
            tokio::time::advance(Duration::from_secs(59)).await;
            wire.send(progress_frame(&request, 1.0, "still working"))
                .await;
            tokio::time::timeout(Duration::from_millis(100), progress_rx.changed())
                .await
                .expect("progress must arrive before the operation deadline")
                .unwrap();
        }
        let sibling = wire.call(None);
        let sibling_frame = read_frame(&mut wire.frames).await;
        if time_out {
            tokio::time::advance(Duration::from_millis(1010)).await;
            assert!(
                matches!(
                    tokio::time::timeout(Duration::from_millis(100), call).await,
                    Ok(Err(NativeMcpFailure::TimedOut))
                ),
                "progress must not reset the 60 second deadline"
            );
        } else {
            cancel.cancel();
            assert!(matches!(
                tokio::time::timeout(Duration::from_millis(100), call).await,
                Ok(Err(NativeMcpFailure::Cancelled))
            ));
        }
        let cancellation = read_frame(&mut wire.frames).await;
        assert_eq!(cancellation["method"], "$/cancel_request");
        assert_eq!(cancellation["params"]["requestId"], request["id"]);

        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(
            !driver.lifetime.is_cancelled(),
            "an unanswered hop cancellation must not close stdio"
        );
        wire.barrier().await;
        wire.reply(&sibling_frame, json!({"value":"sibling"})).await;
        assert_eq!(
            call_result(sibling).await.ok(),
            Some(json!({"value":"sibling"}))
        );

        let mut next = wire.call(None);
        let next_frame = read_frame(&mut wire.frames).await;
        assert_ne!(next_frame["id"], request["id"]);
        // A late unavailable error must neither complete the new call nor retire its server.
        wire.send(json!({"jsonrpc":"2.0", "id":request["id"],
            "error":{"code":-32002,"message":"late"}}))
            .await;
        wire.barrier().await;
        tokio::time::timeout(Duration::from_millis(100), async {
            while driver.active.slots.lock().unwrap().len() != 1 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("late response must settle only the cancelled slot");
        assert!(futures_util::poll!(&mut next).is_pending());
        wire.reply(&next_frame, json!({"value":"new"})).await;
        assert_eq!(call_result(next).await.ok(), Some(json!({"value":"new"})));

        // A second unanswered cancellation still consumes a slot past the old grace period.
        let calls: Vec<_> = (0..MAX_ACTIVE_OPERATIONS).map(|_| operation()).collect();
        let cancel = calls[0].cancel.clone();
        let mut calls: Vec<_> = calls
            .into_iter()
            .map(|op| Box::pin(driver.request(&server, op)))
            .collect();
        for call in &mut calls {
            assert!(futures_util::poll!(call.as_mut()).is_pending());
            assert_eq!(read_frame(&mut wire.frames).await["method"], "mcp/message");
        }
        cancel.cancel();
        assert!(matches!(
            calls.remove(0).await,
            Err(NativeMcpFailure::Cancelled)
        ));
        assert_eq!(
            read_frame(&mut wire.frames).await["method"],
            "$/cancel_request"
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_overloaded(
            driver.request(&server, operation()),
            "unsettled SDK requests stay charged",
        )
        .await;
        wire.barrier().await;
        wire.stop().await;
        drop(calls);
        assert!(driver.active.slots.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_native_sdk_stdio_write_closes_connection() {
        let mut wire = Wire::connect().await;
        let driver = wire.driver.clone();
        let server = McpServerAcpId::new("p7");
        let cancel = CancellationToken::new();
        let call = driver.request(
            &server,
            NativeMcpOperation {
                method: NativeMcpMethod::CallTool,
                params: json!({"arguments": {"text": "x".repeat(32 * 1024)}})
                    .as_object()
                    .unwrap()
                    .clone(),
                attribution: None,
                cancel: cancel.clone(),
                progress: None,
            },
        );
        tokio::pin!(call);
        assert!(futures_util::poll!(call.as_mut()).is_pending());
        // Observe the first bytes without draining the rest of the frame.
        assert!(!wire.frames.get_mut().fill_buf().await.unwrap().is_empty());
        cancel.cancel();
        assert!(matches!(call.await, Err(NativeMcpFailure::Cancelled)));
        tokio::time::timeout(Duration::from_secs(3), wire.server)
            .await
            .expect("a partially written frame cannot be withdrawn or left stalled")
            .unwrap();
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
