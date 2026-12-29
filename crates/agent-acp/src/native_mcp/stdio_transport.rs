//! Physical writer boundary for native requests on SDK stdio connections.

use super::driver::{NativeMcpLink, decode_sdk_reply};
use agent_client_protocol::{
    Channel, Client, JsonRpcMessage, RawJsonRpcError, RawJsonRpcId, RawJsonRpcMessage,
    RawJsonRpcParams, RawJsonRpcRequest, RawJsonRpcResponse, TransportFrame, v1::ConnectionTo,
};
use futures_util::{Stream, StreamExt};
use querymt_agent_kernel::acp::protocol::MessageMcpRequest;
use querymt_agent_kernel::agent::local_session::WeakLocalSession;
use querymt_agent_kernel::agent::native_mcp::{NativeMcpFailure, NativeMcpSetup};
use serde_json::Value;
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

// The write staging queues backpressure SDK capture, not SDK admission.
// Hop cancellation has its own reserve and cannot interleave frame bytes.
const MCP_FRAME_BYTES: usize = 2 * 1024 * 1024;
const DATA_QUEUE: usize = 16;
const CONTROL_QUEUE: usize = 8;
const CANCEL_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const CANCEL_METHOD: &str = "$/cancel_request";

#[derive(Clone, Default)]
struct Dispatches(Arc<Mutex<HashMap<RawJsonRpcId, Dispatch>>>);

// Only setup responses have state to commit at the writer boundary.
#[derive(Default)]
struct InboundRequests {
    pending: Mutex<HashMap<RawJsonRpcId, SetupResponse>>,
}

enum SetupResponse {
    Initialize,
    Declare {
        session: Option<String>,
        servers: Vec<String>,
        actor: Option<Box<WeakLocalSession>>,
        provisional: Option<NativeMcpSetup>,
    },
    Remove(String),
}

impl SetupResponse {
    fn for_request(request: &RawJsonRpcRequest) -> Option<Self> {
        if request.method.as_ref() == "initialize" {
            return Some(Self::Initialize);
        }
        let Some(RawJsonRpcParams::Object(params)) = &request.params else {
            return None;
        };
        let session = params.get("sessionId").and_then(Value::as_str);
        match request.method.as_ref() {
            "session/close" | "session/delete" => Some(Self::Remove(session?.into())),
            "session/new" | "session/load" | "session/resume" => {
                // The typed handler validates the request. Only retain bounded
                // native declarations, never the setup payload or peer config.
                let servers = params
                    .get("mcpServers")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|server| server["type"] == "acp")
                    .filter_map(|server| server["serverId"].as_str())
                    .filter(|id| id.len() <= 1024)
                    .take(128)
                    .map(str::to_owned)
                    .collect();
                Some(Self::Declare {
                    session: session
                        .filter(|id| request.method.as_ref() != "session/new" && id.len() <= 1024)
                        .map(str::to_owned),
                    servers,
                    actor: None,
                    provisional: None,
                })
            }
            _ => None,
        }
    }
}

impl InboundRequests {
    fn track_setup(&self, request: &RawJsonRpcRequest) {
        if let Some(setup) = SetupResponse::for_request(request) {
            // Correlate setup metadata without policing SDK request IDs.
            self.pending
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .entry(request.id.clone())
                .or_insert(setup);
        }
    }

    fn setup_response(&self, id: &RawJsonRpcId) -> Option<SetupResponse> {
        self.pending
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteState {
    Queued,
    Started,
    Written,
    CancelFlushed,
}

#[derive(Clone)]
struct Dispatch {
    cancel: CancellationToken,
    state: watch::Sender<WriteState>,
}

/// The physical half of an SDK connection. The owner drives `run` alongside
/// the SDK using the returned channel, and drops both futures on revocation.
pub struct NativeStdioTransport {
    channel: Channel,
    dispatches: Dispatches,
    lifetime: CancellationToken,
    initialized: Arc<AtomicBool>,
    inbound: Arc<InboundRequests>,
}

/// Cloneable handle for binding the SDK's allocator and pending response table
/// to this transport's physical writer.
#[derive(Clone)]
pub struct NativeStdioLink {
    dispatches: Dispatches,
    lifetime: CancellationToken,
    initialized: Arc<AtomicBool>,
    inbound: Arc<InboundRequests>,
}

#[tokio::test]
async fn sdk_output_close_drains_without_input_eof() {
    let lifetime = CancellationToken::new();
    let (transport, sdk, _link) = NativeStdioTransport::new(lifetime.clone());
    let (reader, _peer) = tokio::io::duplex(128);
    drop(sdk);
    tokio::time::timeout(
        Duration::from_secs(2),
        transport.run(reader, tokio::io::sink()),
    )
    .await
    .expect("writer must finish when SDK output closes")
    .unwrap();
    assert!(lifetime.is_cancelled());
}

impl NativeStdioTransport {
    pub fn new(lifetime: CancellationToken) -> (Self, Channel, NativeStdioLink) {
        let (sdk, channel) = Channel::duplex();
        let dispatches = Dispatches::default();
        let initialized = Arc::new(AtomicBool::new(false));
        let inbound = Arc::new(InboundRequests::default());
        let link = NativeStdioLink {
            dispatches: dispatches.clone(),
            lifetime: lifetime.clone(),
            initialized: initialized.clone(),
            inbound: inbound.clone(),
        };
        (
            Self {
                channel,
                dispatches,
                lifetime,
                initialized,
                inbound,
            },
            sdk,
            link,
        )
    }

    pub async fn run(
        self,
        reader: impl AsyncRead + Unpin,
        writer: impl AsyncWrite + Unpin,
    ) -> io::Result<()> {
        let Self {
            channel,
            dispatches,
            lifetime,
            initialized,
            inbound,
        } = self;
        let _revoke = lifetime.clone().drop_guard();
        let (rx, tx) = channel.into_parts();
        let (data_tx, data_rx) = mpsc::channel::<WriteFrame>(DATA_QUEUE);
        let (control_tx, control_rx) = mpsc::channel(CONTROL_QUEUE);
        // Only SDK capture owns the data lane; reverse replies must not prevent drain.
        let replies = data_tx.downgrade();
        let deliver = |frame| {
            if let TransportFrame::Single(RawJsonRpcMessage::Request(request)) = &frame {
                if request.method.as_ref() == super::MESSAGE_METHOD {
                    return reject_reverse_request(&replies, &request.id);
                }
                inbound.track_setup(request);
            }
            tx.unbounded_send(frame)
                .map_err(|_| io::ErrorKind::BrokenPipe.into())
        };
        tokio::select! {
            biased;
            _ = lifetime.cancelled() => Ok(()),
            result = read_frames(reader, &dispatches, &deliver) => { lifetime.cancel(); result },
            result = write_frames(writer, data_rx, control_rx, &deliver) => { lifetime.cancel(); result },
            result = capture_frames(rx, &dispatches, data_tx, control_tx, &deliver, &inbound, &initialized) => { lifetime.cancel(); result },
        }
    }
}

impl NativeStdioLink {
    pub(crate) fn is_initialized(&self) -> bool {
        self.initialized.load(Ordering::Acquire)
    }

    pub(crate) async fn respond_setup<T>(
        &self,
        agent: &querymt_agent_kernel::agent::AgentRuntime,
        session: Option<&str>,
        responder: agent_client_protocol::v1::Responder<T>,
        result: Result<T, agent_client_protocol::Error>,
        mut provisional: Option<NativeMcpSetup>,
    ) -> Result<(), agent_client_protocol::Error>
    where
        T: agent_client_protocol::JsonRpcResponse,
    {
        let responder = responder.into_raw();
        if let Some(session) = session.filter(|_| result.is_ok()) {
            let needs_actor = {
                let pending = self
                    .inbound
                    .pending
                    .lock()
                    .unwrap_or_else(|err| err.into_inner());
                matches!(pending.get(responder.id()), Some(SetupResponse::Declare { servers, .. }) if !servers.is_empty())
            };
            if needs_actor {
                let actor = agent
                    .local_session_ref(session)
                    .await
                    .ok()
                    .and_then(|endpoint| endpoint.local().map(|local| local.downgrade()));
                let mut pending = self
                    .inbound
                    .pending
                    .lock()
                    .unwrap_or_else(|err| err.into_inner());
                if let Some(SetupResponse::Declare {
                    actor: staged,
                    provisional: setup,
                    ..
                }) = pending.get_mut(responder.id())
                {
                    *staged = actor.map(Box::new);
                    *setup = provisional.take();
                }
            }
        }
        drop(provisional);
        let id = responder.id().clone();
        let sent = responder.respond_with_result(result);
        if sent.is_err() {
            self.inbound.setup_response(&id);
        }
        sent
    }

    pub fn bind(self, sdk: ConnectionTo<Client>) -> impl NativeMcpLink {
        StdioLink {
            sdk,
            dispatches: self.dispatches,
            lifetime: self.lifetime,
        }
    }
}

struct StdioLink {
    sdk: ConnectionTo<Client>,
    dispatches: Dispatches,
    lifetime: CancellationToken,
}

struct DispatchGuard<'a>(&'a Dispatches, RawJsonRpcId);

impl Drop for DispatchGuard<'_> {
    fn drop(&mut self) {
        self.0
            .0
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(&self.1);
    }
}

#[async_trait::async_trait]
impl NativeMcpLink for StdioLink {
    async fn request(
        &self,
        req: MessageMcpRequest,
        cancel: CancellationToken,
    ) -> Result<Value, NativeMcpFailure> {
        if self.lifetime.is_cancelled() || self.sdk.is_incoming_closed() {
            return Err(NativeMcpFailure::Disconnected);
        }
        if cancel.is_cancelled() {
            return Err(NativeMcpFailure::Cancelled);
        }
        let message = req
            .to_untyped_message()
            .map_err(|_| NativeMcpFailure::InvalidCarrier)?;
        let prepared = self.sdk.prepare_request(message);
        let id = prepared.raw_id().clone();
        let (state, mut writes) = watch::channel(WriteState::Queued);
        self.dispatches
            .0
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(
                id.clone(),
                Dispatch {
                    state,
                    cancel: cancel.clone(),
                },
            );
        let _dispatch = DispatchGuard(&self.dispatches, id);
        let cancellation = prepared.cancellation_handle();
        let response = prepared.block_task();
        tokio::pin!(response);
        let outcome = tokio::select! {
            biased;
            reply = &mut response => reply,
            _ = cancel.cancelled() => {
                let flush_cancel = async {
                    // A queued request settles locally if the writer withdraws it.
                    // Otherwise the started frame must finish before the hop cancel can flush.
                    if writes.wait_for(|state| *state != WriteState::Queued).await.is_ok() {
                        let _ = cancellation.cancel();
                        let _ = writes.wait_for(|state| *state == WriteState::CancelFlushed).await;
                    }
                };
                tokio::select! {
                    biased;
                    reply = &mut response => reply,
                    flushed = tokio::time::timeout(CANCEL_WRITE_TIMEOUT, flush_cancel) => {
                        if flushed.is_err() {
                            self.lifetime.cancel();
                            return Err(NativeMcpFailure::Disconnected);
                        }
                        // The wire is healthy; a missing peer reply only holds this SDK slot.
                        response.await
                    }
                }
            },
        };
        if outcome.is_err() && self.lifetime.is_cancelled() {
            return Err(NativeMcpFailure::Disconnected);
        }
        // Local withdrawal may settle the SDK slot before the worker polls
        // cancellation. It is not a provider error.
        if cancel.is_cancelled() && *writes.borrow() == WriteState::Queued {
            return Err(NativeMcpFailure::Cancelled);
        }
        decode_sdk_reply(&self.sdk, outcome)
    }
}

async fn read_frames(
    reader: impl AsyncRead + Unpin,
    dispatches: &Dispatches,
    deliver: impl Fn(TransportFrame) -> io::Result<()>,
) -> io::Result<()> {
    let mut reader = BufReader::new(reader);
    let mut bytes = Vec::new();
    while read_frame(&mut reader, &mut bytes).await? {
        let line = String::from_utf8_lossy(bytes.strip_suffix(b"\r").unwrap_or(&bytes));
        let mut frame = TransportFrame::parse_json(&line);
        let dispatch = match &frame {
            TransportFrame::Single(RawJsonRpcMessage::Response(reply)) => dispatches
                .0
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .get(reply.id())
                .cloned(),
            _ => None,
        };
        let premature = dispatch.as_ref().is_some_and(|dispatch| {
            matches!(
                *dispatch.state.borrow(),
                WriteState::Queued | WriteState::Started
            )
        });
        if !premature {
            if line.len() > MCP_FRAME_BYTES {
                match &frame {
                    TransportFrame::Single(RawJsonRpcMessage::Response(reply))
                        if dispatch.is_some() =>
                    {
                        frame = TransportFrame::Single(
                            RawJsonRpcResponse::new(
                                reply.id().clone(),
                                Err(Box::new(RawJsonRpcError::new(
                                    -32004,
                                    "MCP frame limit exceeded",
                                ))),
                            )
                            .into(),
                        );
                    }
                    TransportFrame::Single(RawJsonRpcMessage::Notification(notice))
                        if notice.method.as_ref() == super::MESSAGE_METHOD =>
                    {
                        bytes.clear();
                        tokio::task::consume_budget().await;
                        continue;
                    }
                    _ => {}
                }
            }
            deliver(frame)?;
        }
        bytes.clear();
        tokio::task::consume_budget().await;
    }
    Ok(())
}

async fn read_frame(
    reader: &mut BufReader<impl AsyncRead + Unpin>,
    bytes: &mut Vec<u8>,
) -> io::Result<bool> {
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            return Ok(!bytes.is_empty());
        }
        let end = buf.iter().position(|byte| *byte == b'\n');
        let len = end.unwrap_or(buf.len());
        bytes.extend_from_slice(&buf[..len]);
        reader.consume(len + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(true);
        }
    }
}

fn is_hop_cancel(frame: &TransportFrame) -> bool {
    matches!(frame, TransportFrame::Single(RawJsonRpcMessage::Notification(notice))
        if notice.method.as_ref() == CANCEL_METHOD)
}

struct WriteFrame {
    bytes: Vec<u8>,
    native: Option<(RawJsonRpcId, Dispatch)>,
    cancel_flushed: Option<watch::Sender<WriteState>>,
}

async fn capture_frames(
    mut rx: impl Stream<Item = TransportFrame> + Unpin,
    dispatches: &Dispatches,
    data: mpsc::Sender<WriteFrame>,
    control: mpsc::Sender<WriteFrame>,
    deliver: impl Fn(TransportFrame) -> io::Result<()>,
    inbound: &InboundRequests,
    initialized: &AtomicBool,
) -> io::Result<()> {
    let mut declarations = HashMap::<String, (Box<WeakLocalSession>, Vec<String>)>::new();
    while let Some(mut frame) = rx.next().await {
        let lane = if is_hop_cancel(&frame) {
            &control
        } else {
            &data
        };
        let permit = lane
            .reserve()
            .await
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        let native = match &mut frame {
            TransportFrame::Single(RawJsonRpcMessage::Request(request))
                if request.method.as_ref() == super::MESSAGE_METHOD =>
            {
                if let Some(RawJsonRpcParams::Object(params)) = &mut request.params {
                    let allowed = params
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .and_then(|session| declarations.get(session))
                        .zip(params.get("serverId").and_then(Value::as_str))
                        .is_some_and(|((actor, servers), server)| {
                            live_actor(actor) && servers.iter().any(|id| id == server)
                        });
                    if !allowed {
                        params.remove("sessionId");
                        params.remove("toolCallId");
                    }
                }
                let dispatch = dispatches
                    .0
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .get(&request.id)
                    .cloned()
                    .ok_or_else(|| io::Error::other("untracked native MCP request"))?;
                Some((request.id.clone(), dispatch))
            }
            _ => None,
        };
        let setup = match &frame {
            TransportFrame::Single(RawJsonRpcMessage::Response(RawJsonRpcResponse::Result {
                id,
                result,
            })) => inbound.setup_response(id).map(|setup| match setup {
                SetupResponse::Declare {
                    session: None,
                    servers,
                    actor,
                    provisional,
                } => SetupResponse::Declare {
                    session: result
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    servers,
                    actor,
                    provisional,
                },
                setup => setup,
            }),
            TransportFrame::Single(RawJsonRpcMessage::Response(reply)) => {
                inbound.setup_response(reply.id());
                None
            }
            _ => None,
        };
        if let Some(SetupResponse::Declare {
            session: Some(session),
            servers,
            actor: Some(actor),
            ..
        }) = &setup
            && !servers.is_empty()
            && live_actor(actor)
        {
            declarations.retain(|_, (actor, _)| live_actor(actor));
            if declarations.len() >= 256 && !declarations.contains_key(session) {
                return Err(io::Error::other("ACP session declaration limit exceeded"));
            }
        }
        let cancel_flushed = match &frame {
            TransportFrame::Single(RawJsonRpcMessage::Notification(notice))
                if notice.method.as_ref() == CANCEL_METHOD =>
            {
                match &notice.params {
                    Some(RawJsonRpcParams::Object(params)) => params
                        .get("requestId")
                        .and_then(|id| serde_json::from_value::<RawJsonRpcId>(id.clone()).ok())
                        .and_then(|id| {
                            dispatches
                                .0
                                .lock()
                                .unwrap_or_else(|err| err.into_inner())
                                .get(&id)
                                .map(|dispatch| dispatch.state.clone())
                        }),
                    _ => None,
                }
            }
            _ => None,
        };
        let bytes = serialize_frame(frame)?;
        if let Some((id, _)) = &native
            && bytes.len() - 1 > MCP_FRAME_BYTES
        {
            let reply = RawJsonRpcResponse::new(
                id.clone(),
                Err(Box::new(RawJsonRpcError::new(
                    -32004,
                    "MCP frame limit exceeded",
                ))),
            );
            deliver(TransportFrame::Single(reply.into()))?;
            continue;
        }
        permit.send(WriteFrame {
            bytes,
            native,
            cancel_flushed,
        });
        // Both successful setup responses and native calls use this FIFO.
        // No attributed request can overtake the response that enables it.
        match setup {
            Some(SetupResponse::Initialize) => initialized.store(true, Ordering::Release),
            Some(SetupResponse::Declare {
                session: Some(session),
                servers,
                actor: Some(actor),
                provisional,
            }) if !servers.is_empty() && live_actor(&actor) => {
                declarations.insert(session, (actor, servers));
                if let Some(provisional) = provisional {
                    provisional.commit();
                }
            }
            Some(
                SetupResponse::Declare {
                    session: Some(session),
                    ..
                }
                | SetupResponse::Remove(session),
            ) => {
                declarations.remove(&session);
            }
            _ => {}
        }
        tokio::task::consume_budget().await;
    }
    // Dropping the lane senders lets the writer drain accepted frames.
    drop((data, control));
    std::future::pending().await
}

fn live_actor(actor: &WeakLocalSession) -> bool {
    actor.upgrade().is_some_and(|actor| actor.is_alive())
}

fn reject_reverse_request(
    replies: &mpsc::WeakSender<WriteFrame>,
    id: &RawJsonRpcId,
) -> io::Result<()> {
    // Invalid reverse carriers cannot close the ordinary ACP connection.
    let Some(replies) = replies.upgrade() else {
        return Ok(());
    };
    let Ok(permit) = replies.try_reserve() else {
        return Ok(());
    };
    let reject = |id| {
        let reply = RawJsonRpcResponse::new(
            id,
            Err(Box::new(RawJsonRpcError::new(
                -32600,
                "MCP-over-ACP requests must originate from the agent",
            ))),
        );
        serialize_frame(TransportFrame::Single(reply.into()))
    };
    let mut bytes = reject(id.clone())?;
    if bytes.len() - 1 > MCP_FRAME_BYTES {
        bytes = reject(RawJsonRpcId::Null)?;
    }
    permit.send(WriteFrame {
        bytes,
        native: None,
        cancel_flushed: None,
    });
    Ok(())
}

fn serialize_frame(frame: TransportFrame) -> io::Result<Vec<u8>> {
    let TransportFrame::Single(message) = frame else {
        return Err(io::Error::other("unexpected malformed ACP output"));
    };
    let mut output = serde_json::to_vec(&message)?;
    output.push(b'\n');
    Ok(output)
}

async fn write_frames(
    mut writer: impl AsyncWrite + Unpin,
    mut data: mpsc::Receiver<WriteFrame>,
    mut control: mpsc::Receiver<WriteFrame>,
    deliver: impl Fn(TransportFrame) -> io::Result<()>,
) -> io::Result<()> {
    loop {
        let frame = tokio::select! {
            biased;
            Some(frame) = control.recv() => frame,
            Some(frame) = data.recv() => frame,
            else => return Ok(()),
        };
        if let Some((id, dispatch)) = frame.native {
            let offset;
            tokio::select! {
                biased;
                _ = dispatch.cancel.cancelled() => {
                    // Release the SDK response slot without a request or a hop
                    // cancellation reaching the wire.
                    drop(frame.bytes);
                    let reply = RawJsonRpcResponse::new(id, Err(Box::new(RawJsonRpcError::new(-32800, "Cancelled before dispatch"))));
                    deliver(TransportFrame::Single(reply.into()))?;
                    continue;
                }
                written = writer.write(&frame.bytes) => {
                    offset = written?;
                    if offset == 0 {
                        return Err(io::ErrorKind::WriteZero.into());
                    }
                    dispatch.state.send_replace(WriteState::Started);
                }
            }
            writer.write_all(&frame.bytes[offset..]).await?;
            drop(frame.bytes);
            dispatch.state.send_replace(WriteState::Written);
        } else {
            writer.write_all(&frame.bytes).await?;
        }
        writer.flush().await?;
        if let Some(state) = frame.cancel_flushed {
            state.send_replace(WriteState::CancelFlushed);
        }
    }
}
