//! Standalone WebSocket ACP server.
//!
//! This module provides a pure ACP server over WebSocket without any dashboard UI.
//! Session catalog updates are advertised on the JSON-RPC dispatch path after
//! `session/new`, `session/load`, and `session/resume`. Live events fan out per
//! subscribed connection, while interactive ACP requests use a session-scoped bridge.
//!
//! ## Usage
//!
//! ```rust,no_run
//! use querymt_agent::api::Agent;
//! use querymt_agent::acp::websocket::serve_websocket;
//!
//! # async fn example() -> anyhow::Result<()> {
//! let agent = Agent::builder()
//!     .provider("anthropic", "claude-sonnet-4-20250514")
//!     .build()
//!     .await?;
//!
//! // Start standalone WebSocket server on ws://127.0.0.1:3030/acp/ws
//! serve_websocket(agent.inner(), "127.0.0.1:3030").await?;
//! # Ok(())
//! # }
//! ```

use crate::acp::client_bridge::{ClientBridgeMessage, ClientBridgeSender};
use crate::acp::protocol::{Error, ExtNotification, RequestPermissionResponse};
use crate::acp::protocol::{MessageMcpNotification, MessageMcpRequest};
use crate::acp::shared::{
    AcpLiveEventTranslator, PendingElicitationMap, RpcDispatchContext, RpcMessage, SessionOwnerMap,
    convert_elicitation_response_value, convert_permission_response_value,
    create_elicitation_request, handle_rpc_message_scoped, is_event_owned,
    queue_rpc_output_with_frames,
};
use crate::acp::shutdown;
use crate::event_fanout::EventFanout;
#[cfg(any(feature = "dashboard-server", test))]
use axum::http::{HeaderMap, header};
use axum::{
    Router,
    extract::{
        ConnectInfo, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{Sink, Stream, future::poll_fn};
use querymt_agent_acp::native_mcp::{
    MESSAGE_METHOD, decode_carrier, decode_reply,
    driver::{NativeMcpDriver, NativeMcpLink},
};
use querymt_agent_kernel::agent::local_session::WeakLocalSession;
use querymt_agent_kernel::agent::native_mcp::{NativeMcpFailure, NativeMcpScope};
#[cfg(feature = "remote")]
use querymt_agent_mesh::RemoteMeshExt as _;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::task::{Context, Poll};
use tokio::sync::{Mutex, Semaphore, mpsc, oneshot};
use tokio::time::Duration;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use uuid::Uuid;

/// State for standalone WebSocket ACP server
#[derive(Clone)]
pub(crate) struct WsServerState {
    pub(crate) agent: Arc<crate::agent::AgentRuntime>,
    pub(crate) pending_elicitations: PendingElicitationMap,
    pub(crate) event_source: Arc<EventFanout>,
    pub(crate) session_owners: SessionOwnerMap,
    pub(crate) connection_bridges: Arc<Mutex<HashMap<String, ClientBridgeSender>>>,
    pub(crate) elicitation_recovery:
        crate::control::elicitation_recovery::ElicitationRecoveryRegistry,
    session_reconciliation_locks: Arc<Mutex<HashMap<String, Weak<Mutex<()>>>>>,
}

impl WsServerState {
    pub(crate) fn new(agent: Arc<crate::agent::AgentRuntime>) -> Self {
        Self {
            event_source: agent.config.event_sink.fanout().clone(),
            pending_elicitations: agent.pending_elicitations(),
            session_owners: SessionOwnerMap::default(),
            connection_bridges: Arc::new(Mutex::new(HashMap::new())),
            elicitation_recovery: Default::default(),
            session_reconciliation_locks: Arc::new(Mutex::new(HashMap::new())),
            agent,
        }
    }
}

/// Shared ACP server state for embedders that provide their own byte transport.
///
/// Reuse one server for connections sharing an agent so disconnect cleanup can
/// restore a surviving connection's session bridge. Connections retain this state
/// independently; dropping the server does not close them.
pub struct EmbeddedAcpServer {
    state: WsServerState,
}

/// Opaque ACP connection adapter for embedders that provide their own byte transport.
///
/// Dropping immediately cancels the connection, but shared-state cleanup is
/// best-effort. If no Tokio runtime is current or it shuts down, cleanup may not
/// finish. Await [`Self::close`] to completion before dropping to guarantee cleanup.
pub struct EmbeddedAcpConnection {
    state: WsServerState,
    connection: ConnectionEventState,
    native: NativeJsonConnection,
    cleanup: Option<tokio::task::JoinHandle<()>>,
    output: mpsc::WeakSender<String>,
    session_bridge: ClientBridgeSender,
    translator: Arc<StdMutex<AcpLiveEventTranslator>>,
    session_load: Arc<StdMutex<crate::acp::shared::AcpSessionLoadPreferences>>,
    session_hooks: Option<Arc<dyn crate::acp::shared::AcpSessionHooks>>,
}

impl EmbeddedAcpServer {
    /// Create a server that shares session ownership across its connections.
    pub fn new(agent: Arc<crate::agent::AgentRuntime>) -> Self {
        Self {
            state: WsServerState::new(agent),
        }
    }

    /// Open a connection and return the sole receiver for its server output.
    pub async fn open(
        &self,
        session_hooks: Option<Arc<dyn crate::acp::shared::AcpSessionHooks>>,
    ) -> (EmbeddedAcpConnection, mpsc::Receiver<String>) {
        let state = self.state.clone();
        let conn_id = Uuid::new_v4().to_string();
        state
            .elicitation_recovery
            .register_connection(conn_id.clone(), false)
            .await;

        let (tx, data, control, writer) = JsonWriter::new();
        let (output, rx) = mpsc::channel::<String>(1);
        let pending_requests = Arc::new(Mutex::new(HashMap::new()));
        let connection_cancel = CancellationToken::new();
        let (bridge_tx, bridge_rx) = mpsc::channel::<ClientBridgeMessage>(100);
        let session_bridge = ClientBridgeSender::for_connection(bridge_tx, conn_id.clone());
        state
            .connection_bridges
            .lock()
            .await
            .insert(conn_id.clone(), session_bridge.clone());

        let connection = ConnectionEventState {
            conn_id: conn_id.clone(),
            tx: tx.clone(),
            pending_requests: pending_requests.clone(),
            forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: connection_cancel.clone(),
            delivery: crate::acp::delivery::ConnectionDelivery::new(
                Some(state.agent.config.event_sink.journal().clone()),
                connection_cancel,
            ),
        };
        let translator = Arc::new(StdMutex::new(AcpLiveEventTranslator::new()));
        let session_load = Arc::new(StdMutex::new(
            crate::acp::shared::AcpSessionLoadPreferences::default(),
        ));
        spawn_event_forwarders(state.clone(), connection.clone(), translator.clone());
        let native = NativeJsonConnection::new(&connection, data, control);
        let bridge_task = tokio::spawn(run_websocket_bridge(
            bridge_rx,
            tx,
            pending_requests,
            connection.request_counter.clone(),
            conn_id.clone(),
            connection.connection_cancel.clone(),
        ));
        let output_weak = output.downgrade();
        let cleanup = tokio::spawn({
            let state = state.clone();
            let native = native.clone();
            let cancel = connection.connection_cancel.clone();
            async move {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {},
                    _ = writer.embedded(output) => {},
                }
                cancel.cancel();
                bridge_task.abort();
                let _ = bridge_task.await;
                native.shutdown().await;
                cancel_pending_websocket_requests(&native.link.edge.pending_requests).await;
                state
                    .elicitation_recovery
                    .remove_connection(&conn_id, state.agent.as_ref())
                    .await;
                reconcile_websocket_disconnect(&state, &conn_id).await;
            }
        });

        (
            EmbeddedAcpConnection {
                state,
                connection,
                native,
                cleanup: Some(cleanup),
                output: output_weak,
                session_bridge,
                translator,
                session_load,
                session_hooks,
            },
            rx,
        )
    }
}

impl EmbeddedAcpConnection {
    /// Open a standalone connection with its own server state.
    ///
    /// For multiple connections sharing an agent, reuse [`EmbeddedAcpServer`]
    /// instead so session bridge fallback can find surviving connections.
    pub async fn open(
        agent: Arc<crate::agent::AgentRuntime>,
        session_hooks: Option<Arc<dyn crate::acp::shared::AcpSessionHooks>>,
    ) -> (Self, mpsc::Receiver<String>) {
        EmbeddedAcpServer::new(agent).open(session_hooks).await
    }

    /// Route a client request or response into the existing ACP WebSocket engine.
    pub async fn receive_json(&self, json: &str) -> Result<(), serde_json::Error> {
        if json.len() > JSON_FRAME_LIMIT {
            self.connection.connection_cancel.cancel();
            return Err(serde::de::Error::custom("ACP frame limit exceeded"));
        }
        if self.connection.connection_cancel.is_cancelled() {
            return Err(serde::de::Error::custom("ACP connection closed"));
        }
        let inbound = serde_json::from_str::<InboundWsMessage>(json)?;
        self.native
            .receive(inbound, &self.state, || RpcDispatchContext {
                session_hooks: self.session_hooks.clone(),
                session_bridge: Some(self.session_bridge.clone()),
                elicitation_recovery: Some(self.state.elicitation_recovery.clone()),
                translator: Some(self.translator.clone()),
                session_load: Some(self.session_load.clone()),
                delivery: Some(self.connection.delivery.clone()),
            })
            .await;
        Ok(())
    }

    /// Enqueue a transport-level response or notification produced by an embedding hook.
    pub async fn send_json(&self, json: String) -> Result<(), mpsc::error::SendError<String>> {
        if self.connection.connection_cancel.is_cancelled()
            || self
                .output
                .upgrade()
                .is_none_or(|output| output.is_closed())
        {
            return Err(mpsc::error::SendError(json));
        }
        self.connection.tx.send(json).await
    }

    /// Close the connection and run the same bridge, pending-request, and session cleanup as WebSocket.
    pub async fn close(&mut self) {
        self.connection.connection_cancel.cancel();
        if let Some(task) = &mut self.cleanup {
            let _ = task.await;
            self.cleanup = None;
        }
    }
}

impl Drop for EmbeddedAcpConnection {
    fn drop(&mut self) {
        self.connection.connection_cancel.cancel();
    }
}

#[derive(Debug)]
pub(crate) struct PendingWsRequest {
    pub(crate) method: &'static str,
    pub(crate) response_tx: oneshot::Sender<Result<serde_json::Value, serde_json::Value>>,
    pub(crate) write: Option<Arc<NativeWrite>>,
}

pub(crate) type PendingWsRequestMap = Arc<Mutex<HashMap<String, PendingWsRequest>>>;

const WEBSOCKET_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

struct PendingWsResponse {
    // Routing removes the map entry before the waiter consumes its reply.
    _slot: tokio::sync::OwnedSemaphorePermit,
    request_key: String,
    response_rx: oneshot::Receiver<Result<serde_json::Value, serde_json::Value>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum InboundWsMessage {
    Request(RpcMessage),
    Response {
        id: serde_json::Value,
        #[serde(default)]
        result: Option<serde_json::Value>,
        #[serde(default)]
        error: Option<serde_json::Value>,
    },
}

const JSON_FRAME_LIMIT: usize = 2 * 1024 * 1024;
const JSON_DATA_CAPACITY: usize = 32;
const JSON_CONTROL_CAPACITY: usize = 16;
const JSON_WRITE_TIMEOUT: Duration = Duration::from_secs(60);
const JSON_RPC_CAPACITY: usize = 16;
const JSON_CANCEL_CAPACITY: usize = 4;
const JSON_CALLBACK_CAPACITY: usize = 64;

struct JsonFrame {
    json: String,
    native: Option<Arc<NativeWrite>>,
}

impl From<String> for JsonFrame {
    fn from(json: String) -> Self {
        Self { json, native: None }
    }
}

#[derive(Debug)]
pub(crate) struct NativeWrite {
    cancel: CancellationToken,
    started: StdMutex<bool>,
}

impl NativeWrite {
    fn started(&self) -> bool {
        *self.started.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl JsonFrame {
    fn publish<E>(self, send: impl FnOnce(String) -> Result<(), E>) -> Result<bool, E> {
        if let Some(native) = self.native {
            let mut started = native.started.lock().unwrap_or_else(|e| e.into_inner());
            if native.cancel.is_cancelled() {
                return Ok(false);
            }
            send(self.json)?;
            *started = true;
        } else {
            send(self.json)?;
        }
        Ok(true)
    }
}

#[derive(Clone)]
pub(crate) struct JsonSender {
    inner: JsonSenderInner,
    callbacks: Arc<Semaphore>,
}

#[derive(Clone)]
enum JsonSenderInner {
    Writer(mpsc::Sender<JsonFrame>),
    #[cfg(test)]
    Direct(mpsc::Sender<String>),
}

#[cfg(test)]
impl From<mpsc::Sender<String>> for JsonSender {
    fn from(tx: mpsc::Sender<String>) -> Self {
        Self {
            inner: JsonSenderInner::Direct(tx),
            callbacks: Arc::new(Semaphore::new(JSON_CALLBACK_CAPACITY)),
        }
    }
}

impl JsonSender {
    async fn send(&self, json: String) -> Result<(), mpsc::error::SendError<String>> {
        if json.len() > JSON_FRAME_LIMIT {
            return Err(mpsc::error::SendError(json));
        }
        match &self.inner {
            JsonSenderInner::Writer(tx) => tx
                .send(json.into())
                .await
                .map_err(|e| mpsc::error::SendError(e.0.json)),
            #[cfg(test)]
            JsonSenderInner::Direct(tx) => tx.send(json).await,
        }
    }
}

struct JsonWriter {
    data: mpsc::Receiver<JsonFrame>,
    control: mpsc::Receiver<String>,
    flush_deadline: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl JsonWriter {
    fn new() -> (
        JsonSender,
        mpsc::Sender<JsonFrame>,
        mpsc::Sender<String>,
        Self,
    ) {
        let (data_tx, data) = mpsc::channel(JSON_DATA_CAPACITY);
        let (control_tx, control) = mpsc::channel(JSON_CONTROL_CAPACITY);
        let sender = JsonSender {
            inner: JsonSenderInner::Writer(data_tx.clone()),
            callbacks: Arc::new(Semaphore::new(JSON_CALLBACK_CAPACITY)),
        };
        (
            sender,
            data_tx,
            control_tx,
            Self {
                data,
                control,
                flush_deadline: None,
            },
        )
    }

    fn poll_frame(&mut self, cx: &mut Context<'_>) -> Poll<Option<JsonFrame>> {
        if let Poll::Ready(Some(control)) = self.control.poll_recv(cx) {
            return Poll::Ready(Some(control.into()));
        }
        self.data.poll_recv(cx)
    }

    fn poll_websocket<S: Sink<Message>>(
        &mut self,
        mut sink: Pin<&mut S>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), S::Error>> {
        if let Some(deadline) = self.flush_deadline.as_mut() {
            if std::future::Future::poll(deadline.as_mut(), cx).is_ready() {
                return Poll::Ready(Ok(()));
            }
            std::task::ready!(sink.as_mut().poll_flush(cx))?;
            self.flush_deadline = None;
        }
        // Use the physical sink, not SplitSink's single-item staging slot.
        std::task::ready!(sink.as_mut().poll_ready(cx))?;
        while let Some(frame) = std::task::ready!(self.poll_frame(cx)) {
            if frame.json.len() > JSON_FRAME_LIMIT {
                break;
            }
            if frame.publish(|json| sink.as_mut().start_send(Message::Text(json.into())))? {
                self.flush_deadline = Some(Box::pin(tokio::time::sleep(JSON_WRITE_TIMEOUT)));
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
        }
        Poll::Ready(Ok(()))
    }

    async fn embedded(mut self, output: mpsc::Sender<String>) {
        while let Ok(Ok(permit)) = tokio::time::timeout(JSON_WRITE_TIMEOUT, output.reserve()).await
        {
            let frame = tokio::select! {
                biased;
                _ = output.closed() => break,
                frame = poll_fn(|cx| self.poll_frame(cx)) => frame,
            };
            let Some(frame) = frame.filter(|frame| frame.json.len() <= JSON_FRAME_LIMIT) else {
                break;
            };
            let _: Result<_, std::convert::Infallible> = frame.publish(|json| {
                permit.send(json);
                Ok(())
            });
        }
    }
}

#[derive(Default)]
struct NativeJsonOrder {
    initialized: bool,
    declarations: HashMap<String, (WeakLocalSession, HashSet<String>)>,
}

#[derive(Clone)]
struct NativeJsonConnection {
    driver: Arc<NativeMcpDriver>,
    scope: NativeMcpScope,
    link: Arc<NativeJsonLink>,
}

struct NativeJsonLink {
    edge: ConnectionEventState,
    data: mpsc::Sender<JsonFrame>,
    control: mpsc::Sender<String>,
    order: StdMutex<NativeJsonOrder>,
    requests: Arc<Semaphore>,
    cancellations: Arc<Semaphore>,
    workers: StdMutex<TaskTracker>,
}

impl NativeJsonConnection {
    fn new(
        edge: &ConnectionEventState,
        data: mpsc::Sender<JsonFrame>,
        control: mpsc::Sender<String>,
    ) -> Self {
        let link = Arc::new(NativeJsonLink {
            edge: edge.clone(),
            data,
            control,
            order: StdMutex::default(),
            requests: Arc::new(Semaphore::new(JSON_RPC_CAPACITY)),
            cancellations: Arc::new(Semaphore::new(JSON_CANCEL_CAPACITY)),
            workers: StdMutex::new(TaskTracker::new()),
        });
        let driver = Arc::new(NativeMcpDriver::new(
            link.clone(),
            edge.connection_cancel.clone(),
        ));
        let scope = NativeMcpScope::new(driver.clone(), edge.connection_cancel.clone());
        Self {
            driver,
            scope,
            link,
        }
    }

    async fn receive(
        &self,
        inbound: InboundWsMessage,
        state: &WsServerState,
        context: impl FnOnce() -> RpcDispatchContext,
    ) {
        match inbound {
            InboundWsMessage::Request(request) => {
                if !self.handle_carrier(&request) {
                    self.spawn_rpc(state.clone(), request, context());
                }
            }
            InboundWsMessage::Response { id, result, error } => {
                route_websocket_response(&self.link.edge.pending_requests, id, result, error).await;
            }
        }
    }

    fn handle_carrier(&self, request: &RpcMessage) -> bool {
        if request.method != MESSAGE_METHOD {
            return false;
        }
        if let Some(id) = &request.id {
            self.reject(id, -32600, "Invalid Request");
        } else if let Ok(notification) =
            serde_json::from_value::<MessageMcpNotification>(request.params.clone())
        {
            self.driver.notification(notification);
        }
        true
    }

    fn reject(&self, id: &Value, code: i32, message: &str) {
        let json = serde_json::json!({"jsonrpc": "2.0", "id": id,
            "error": {"code": code, "message": message}})
        .to_string();
        if json.len() > JSON_FRAME_LIMIT || self.link.control.try_send(json).is_err() {
            self.link.edge.connection_cancel.cancel();
        }
    }

    fn spawn_rpc(&self, state: WsServerState, request: RpcMessage, context: RpcDispatchContext) {
        let cancel = self.link.edge.connection_cancel.clone();
        let workers = self.link.workers.lock().unwrap_or_else(|e| e.into_inner());
        if cancel.is_cancelled() {
            return;
        }
        let lane = if request.method == "session/cancel" {
            &self.link.cancellations
        } else {
            &self.link.requests
        };
        let Ok(permit) = lane.clone().try_acquire_owned() else {
            if let Some(id) = &request.id {
                self.reject(id, -32004, "ACP connection overloaded");
            } else if request.method == "session/cancel" {
                cancel.cancel();
            }
            return;
        };
        let native = self.clone();
        workers.spawn(async move {
            let _permit = permit;
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {},
                _ = native.dispatch_with_recovery(&state, request, context) => {},
            }
        });
    }

    async fn shutdown(&self) {
        self.link.edge.connection_cancel.cancel();
        let workers = {
            let workers = self.link.workers.lock().unwrap_or_else(|e| e.into_inner());
            workers.close();
            workers.clone()
        };
        workers.wait().await;
        self.driver.shutdown().await;
    }

    async fn dispatch_with_recovery(
        &self,
        state: &WsServerState,
        request: RpcMessage,
        context: RpcDispatchContext,
    ) {
        let edge = &self.link.edge;
        let attach_session = (request.method.trim_start_matches('_')
            == crate::control::elicitation_recovery::ELICITATION_RECOVERY_ATTACH_METHOD)
            .then(|| {
                serde_json::from_value::<
                    crate::control::elicitation_recovery::AttachPendingElicitationSessionRequest,
                >(request.params.clone())
                .ok()
                .map(|request| request.session_id)
            })
            .flatten();
        let permission_attach_session =
            if matches!(request.method.as_str(), "session/load" | "session/resume") {
                request.params["sessionId"].as_str().map(str::to_owned)
            } else {
                attach_session.clone()
            };
        self.dispatch(state, request, context).await;
        if let Some(session_id) = permission_attach_session
            && state
                .session_owners
                .owns_interactions(&session_id, &edge.conn_id)
                .await
        {
            redeliver_pending_permissions(&state.agent, &session_id, edge).await;
        }
        if let Some(session_id) = attach_session
            && state
                .session_owners
                .lock()
                .await
                .get(&session_id)
                .is_some_and(|owners| owners.contains(&edge.conn_id))
        {
            deliver_attached_interactions(
                &state.agent,
                &state.elicitation_recovery,
                &session_id,
                edge,
            )
            .await;
        }
    }

    fn notification_frame(cancel: &CancellationToken, json: String) -> Option<JsonFrame> {
        if json.len() > JSON_FRAME_LIMIT {
            cancel.cancel();
            return None;
        }
        Some(json.into())
    }

    async fn dispatch(
        &self,
        state: &WsServerState,
        request: RpcMessage,
        context: RpcDispatchContext,
    ) {
        let setup = match request.method.as_str() {
            "initialize" => JsonSetup::Initialize,
            "session/new" | "session/load" | "session/resume" => JsonSetup::Declare {
                session: (request.method != "session/new")
                    .then(|| request.params["sessionId"].as_str().map(str::to_owned))
                    .flatten(),
                servers: request.params["mcpServers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|server| server["type"] == "acp")
                    .filter_map(|server| server["serverId"].as_str())
                    .filter(|id| id.len() <= 1024)
                    .take(128)
                    .map(str::to_owned)
                    .collect(),
            },
            "session/close" | "session/delete" => request.params["sessionId"]
                .as_str()
                .map_or(JsonSetup::None, |id| JsonSetup::Remove(id.to_owned())),
            _ => JsonSetup::None,
        };
        let initialized = self
            .link
            .order
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .initialized;
        let (scope, provisional) = if initialized && matches!(&setup, JsonSetup::Declare { .. }) {
            let (scope, provisional) = self.scope.begin_setup();
            (Some(scope), Some(provisional))
        } else if matches!(&setup, JsonSetup::Initialize)
            || (initialized
                && (crate::acp::extension::is_mcp_provider_method(&request.method)
                    || matches!(
                        request.method.as_str(),
                        "_querymt/capabilities" | "querymt/capabilities"
                    )))
        {
            (Some(self.scope.clone()), None)
        } else {
            (None, None)
        };
        let cancel = &self.link.edge.connection_cancel;
        let dispatch = handle_rpc_message_scoped(
            state.agent.as_ref(),
            &state.session_owners,
            &state.pending_elicitations,
            &self.link.edge.conn_id,
            request,
            context,
            scope.as_ref(),
        );
        let output = if scope.is_some() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                output = dispatch => output,
            }
        } else {
            dispatch.await
        };
        let success = output
            .response
            .as_ref()
            .and_then(|response| response.result.as_ref());
        let (setup, actor) = match (setup, success) {
            (JsonSetup::Declare { session, servers }, Some(result)) => {
                let session = session.or_else(|| result["sessionId"].as_str().map(str::to_owned));
                let mut actor = None;
                if let Some(id) = &session
                    && !servers.is_empty()
                {
                    actor = state
                        .agent
                        .local_session_ref(id)
                        .await
                        .ok()
                        .and_then(|endpoint| endpoint.local().map(|local| local.downgrade()));
                }
                (JsonSetup::Declare { session, servers }, actor)
            }
            (setup, Some(_)) => (setup, None),
            (_, None) => (JsonSetup::None, None),
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {},
            _ = queue_rpc_output_with_frames(state.agent.as_ref(), &self.link.data, output,
                |json| Self::notification_frame(cancel, json), |permit, json| {
                let mut order = self.link.order.lock().unwrap_or_else(|e| e.into_inner());
                if cancel.is_cancelled() || json.len() > JSON_FRAME_LIMIT {
                    cancel.cancel();
                    return false;
                }
                if let JsonSetup::Declare { session: Some(session), .. } = &setup && actor.is_some() {
                    order.declarations.retain(|_, (actor, _)| actor.upgrade().is_some_and(|actor| actor.is_alive()));
                    if order.declarations.len() >= 256 && !order.declarations.contains_key(session) {
                        cancel.cancel();
                        return false;
                    }
                }
                permit.send(json.into());
                match setup {
                    JsonSetup::Initialize => order.initialized = true,
                    JsonSetup::Declare { session: Some(session), servers } => {
                        if let Some(actor) = actor {
                            order.declarations.insert(session, (actor, servers));
                            if let Some(provisional) = provisional {
                                provisional.commit();
                            }
                        } else {
                            order.declarations.remove(&session);
                        }
                    }
                    JsonSetup::Remove(session) => { order.declarations.remove(&session); }
                    _ => {}
                }
                true
            }) => {},
        }
    }
}

enum JsonSetup {
    None,
    Initialize,
    Declare {
        session: Option<String>,
        servers: HashSet<String>,
    },
    Remove(String),
}

#[async_trait::async_trait]
impl NativeMcpLink for NativeJsonLink {
    async fn request(
        &self,
        mut req: MessageMcpRequest,
        cancel: CancellationToken,
    ) -> Result<Value, NativeMcpFailure> {
        let edge = &self.edge;
        let mut pending = edge.pending_requests.lock().await;
        let (id, key, mut response, control, write) = {
            let order = self.order.lock().unwrap_or_else(|e| e.into_inner());
            if edge.connection_cancel.is_cancelled() || self.data.is_closed() {
                return Err(NativeMcpFailure::Disconnected);
            }
            if cancel.is_cancelled() {
                return Err(NativeMcpFailure::Cancelled);
            }
            let allowed = req.session_id.as_ref().is_some_and(|id| {
                order
                    .declarations
                    .get(id.0.as_ref())
                    .is_some_and(|(actor, servers)| {
                        actor.upgrade().is_some_and(|actor| actor.is_alive())
                            && servers.contains(req.server_id.0.as_ref())
                    })
            });
            if !allowed {
                req.session_id = None;
                req.tool_call_id = None;
            }
            let id = next_websocket_request_id(&edge.request_counter, &edge.conn_id)
                .ok_or(NativeMcpFailure::Overloaded)?;
            let key = response_id_key(&Value::String(id.clone()));
            let json = serde_json::to_string(&websocket_request(&id, MESSAGE_METHOD, &req))
                .map_err(|_| NativeMcpFailure::InvalidCarrier)?;
            if json.len() > JSON_FRAME_LIMIT {
                return Err(NativeMcpFailure::Overloaded);
            }
            let permit = self
                .data
                .try_reserve()
                .map_err(|_| NativeMcpFailure::Overloaded)?;
            let control = self
                .control
                .try_reserve()
                .map_err(|_| NativeMcpFailure::Overloaded)?;
            let write = Arc::new(NativeWrite {
                cancel: cancel.clone(),
                started: StdMutex::new(false),
            });
            let (response_tx, response) = oneshot::channel();
            pending.insert(
                key.clone(),
                PendingWsRequest {
                    method: MESSAGE_METHOD,
                    response_tx,
                    write: Some(write.clone()),
                },
            );
            permit.send(JsonFrame {
                json,
                native: Some(write.clone()),
            });
            (id, key, response, control, write)
        };
        drop(pending);
        let result = tokio::select! {
            biased;
            result = &mut response => result,
            _ = edge.connection_cancel.cancelled() => {
                edge.pending_requests.lock().await.remove(&key);
                return Err(NativeMcpFailure::Disconnected);
            },
            _ = cancel.cancelled() => {
                if edge.pending_requests.lock().await.remove(&key).is_some() {
                    if write.started() {
                        let json = serde_json::json!({"jsonrpc": "2.0", "method": "$/cancel_request",
                            "params": {"requestId": id}});
                        control.send(json.to_string());
                    }
                    return Err(NativeMcpFailure::Cancelled);
                }
                // The reader already claimed the pending entry for completion.
                response.await
            },
        };
        match result.map_err(|_| NativeMcpFailure::Disconnected)? {
            Ok(value) => decode_reply(Ok(decode_carrier(value)?)),
            Err(value) => {
                let error = serde_json::from_value::<Error>(value)
                    .map_err(|_| NativeMcpFailure::InvalidCarrier)?;
                decode_reply(Err(error))
            }
        }
    }
}

fn next_websocket_request_id(counter: &AtomicU64, conn_id: &str) -> Option<String> {
    let mut id = counter.load(Ordering::Relaxed);
    loop {
        let next = id.checked_add(1)?;
        match counter.compare_exchange_weak(id, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Some(format!("querymt:{conn_id}:{id}")),
            Err(current) => id = current,
        }
    }
}

fn websocket_request<T: serde::Serialize>(
    request_id: &str,
    method: &'static str,
    request: &T,
) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "method": method,
        "params": request,
    })
}

fn response_id_key(id: &serde_json::Value) -> String {
    serde_json::to_string(id).unwrap_or_else(|_| "null".to_string())
}

pub(crate) async fn route_websocket_response(
    pending_requests: &PendingWsRequestMap,
    id: serde_json::Value,
    result: Option<serde_json::Value>,
    error: Option<serde_json::Value>,
) -> bool {
    let key = response_id_key(&id);
    let mut pending = pending_requests.lock().await;
    if pending
        .get(&key)
        .is_some_and(|request| request.write.as_ref().is_some_and(|write| !write.started()))
    {
        return false;
    }
    let Some(pending) = pending.remove(&key) else {
        log::debug!("Ignoring WebSocket response with no pending request");
        return false;
    };

    let response = match error {
        Some(error) => Err(error),
        None => Ok(result.unwrap_or(serde_json::Value::Null)),
    };
    if pending.response_tx.send(response).is_err() {
        log::debug!(
            "WebSocket response receiver dropped: method={}",
            pending.method
        );
    }
    true
}

pub(crate) async fn cancel_pending_websocket_requests(pending_requests: &PendingWsRequestMap) {
    let disconnected = {
        let mut pending = pending_requests.lock().await;
        pending
            .drain()
            .map(|(_, request)| request)
            .collect::<Vec<_>>()
    };
    for request in disconnected {
        let _ = request.response_tx.send(Err(serde_json::json!({
            "code": -32000,
            "message": "WebSocket connection closed",
        })));
    }
}

async fn send_websocket_request<T: serde::Serialize>(
    tx: &JsonSender,
    pending_requests: &PendingWsRequestMap,
    request_counter: &AtomicU64,
    conn_id: &str,
    method: &'static str,
    params: &T,
) -> Result<PendingWsResponse, Error> {
    let slot = tx
        .callbacks
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::internal_error().data("ACP callback limit exceeded"))?;
    let request_id =
        next_websocket_request_id(request_counter, conn_id).ok_or_else(Error::internal_error)?;
    let request_key = response_id_key(&serde_json::Value::String(request_id.clone()));
    let json = serde_json::to_string(&websocket_request(&request_id, method, params))
        .map_err(|err| Error::internal_error().data(err.to_string()))?;
    let (response_tx, response_rx) = oneshot::channel();
    {
        let mut pending = pending_requests.lock().await;
        pending.retain(|_, request| !request.response_tx.is_closed());
        pending.insert(
            request_key.clone(),
            PendingWsRequest {
                method,
                response_tx,
                write: None,
            },
        );
    }
    if tx.send(json).await.is_err() {
        pending_requests.lock().await.remove(&request_key);
        return Err(Error::internal_error().data("WebSocket connection closed"));
    }

    Ok(PendingWsResponse {
        _slot: slot,
        request_key,
        response_rx,
    })
}

async fn wait_for_websocket_response(
    pending: PendingWsResponse,
    pending_requests: PendingWsRequestMap,
    connection_cancel: CancellationToken,
    request_timeout: Duration,
) -> Result<serde_json::Value, Error> {
    let result = tokio::select! {
        _ = connection_cancel.cancelled() => {
            Err(Error::internal_error().data("WebSocket connection closed"))
        }
        response = tokio::time::timeout(request_timeout, pending.response_rx) => {
            match response {
                Ok(Ok(Ok(value))) => Ok(value),
                Ok(Ok(Err(error))) => Err(Error::internal_error().data(error)),
                Ok(Err(_)) => Err(Error::internal_error().data("WebSocket response channel dropped")),
                Err(_) => Err(Error::internal_error().data("WebSocket request timed out")),
            }
        }
    };
    pending_requests.lock().await.remove(&pending.request_key);
    result
}

async fn wait_for_websocket_elicitation_response(
    pending: PendingWsResponse,
    pending_requests: PendingWsRequestMap,
    connection_cancel: CancellationToken,
) -> Result<serde_json::Value, Error> {
    let result = tokio::select! {
        _ = connection_cancel.cancelled() => {
            Err(Error::internal_error().data("WebSocket connection closed"))
        }
        response = pending.response_rx => {
            match response {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) => Err(Error::internal_error().data(error)),
                Err(_) => Err(Error::internal_error().data("WebSocket response channel dropped")),
            }
        }
    };
    pending_requests.lock().await.remove(&pending.request_key);
    result
}

pub(crate) async fn run_websocket_bridge(
    rx: mpsc::Receiver<ClientBridgeMessage>,
    tx: impl Into<JsonSender>,
    pending_requests: PendingWsRequestMap,
    request_counter: Arc<AtomicU64>,
    conn_id: String,
    connection_cancel: CancellationToken,
) {
    run_websocket_bridge_with_timeout(
        rx,
        tx,
        pending_requests,
        request_counter,
        conn_id,
        connection_cancel,
        WEBSOCKET_REQUEST_TIMEOUT,
    )
    .await;
}

pub(crate) async fn run_websocket_bridge_with_timeout(
    mut rx: mpsc::Receiver<ClientBridgeMessage>,
    tx: impl Into<JsonSender>,
    pending_requests: PendingWsRequestMap,
    request_counter: Arc<AtomicU64>,
    conn_id: String,
    connection_cancel: CancellationToken,
    request_timeout: Duration,
) {
    let tx = tx.into();
    while let Some(message) = rx.recv().await {
        match message {
            ClientBridgeMessage::Notification(notification) => {
                if send_websocket_notification(&tx, "session/update", &notification)
                    .await
                    .is_err()
                {
                    break;
                }
            }
            ClientBridgeMessage::Flush { response_tx } => {
                let _ = response_tx.send(Ok(()));
            }
            ClientBridgeMessage::ExtNotification(notification) => {
                if send_websocket_ext_notification(&tx, notification)
                    .await
                    .is_err()
                {
                    break;
                }
            }
            ClientBridgeMessage::RequestPermission {
                request,
                response_tx,
            } => {
                match send_websocket_request(
                    &tx,
                    &pending_requests,
                    &request_counter,
                    &conn_id,
                    "session/request_permission",
                    &request,
                )
                .await
                {
                    Ok(pending) => {
                        let pending_requests = pending_requests.clone();
                        let connection_cancel = connection_cancel.clone();
                        tokio::spawn(async move {
                            let result = wait_for_websocket_response(
                                pending,
                                pending_requests,
                                connection_cancel,
                                request_timeout,
                            )
                            .await
                            .and_then(|value| {
                                serde_json::from_value::<RequestPermissionResponse>(value)
                                    .map_err(|err| Error::invalid_params().data(err.to_string()))
                            });
                            let _ = response_tx.send(result);
                        });
                    }
                    Err(error) => {
                        let _ = response_tx.send(Err(error));
                    }
                }
            }
            ClientBridgeMessage::Elicit {
                elicitation_id,
                session_id,
                message,
                requested_schema,
                source,
                response_tx,
            } => {
                let request = match create_elicitation_request(
                    &elicitation_id,
                    session_id,
                    message,
                    requested_schema,
                    &source,
                ) {
                    Ok(request) => request,
                    Err(error) => {
                        let _ = response_tx.send(Err(error));
                        continue;
                    }
                };
                match send_websocket_request(
                    &tx,
                    &pending_requests,
                    &request_counter,
                    &conn_id,
                    "elicitation/create",
                    &request,
                )
                .await
                {
                    Ok(pending) => {
                        let pending_requests = pending_requests.clone();
                        let connection_cancel = connection_cancel.clone();
                        tokio::spawn(async move {
                            let result = wait_for_websocket_elicitation_response(
                                pending,
                                pending_requests,
                                connection_cancel,
                            )
                            .await
                            .and_then(convert_elicitation_response_value);
                            let _ = response_tx.send(result);
                        });
                    }
                    Err(error) => {
                        let _ = response_tx.send(Err(error));
                    }
                }
            }
            ClientBridgeMessage::WorkspaceQuery { response_tx, .. } => {
                let _ = response_tx.send(Err(Error::method_not_found()));
            }
        }
    }
}

async fn send_websocket_notification<T: serde::Serialize>(
    tx: &JsonSender,
    method: &str,
    params: &T,
) -> Result<(), ()> {
    let wire = serde_json::json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    });
    let json = serde_json::to_string(&wire).map_err(|_| ())?;
    tx.send(json).await.map_err(|_| ())
}

async fn send_websocket_ext_notification(
    tx: &JsonSender,
    notification: ExtNotification,
) -> Result<(), ()> {
    let params: serde_json::Value =
        serde_json::from_str(notification.params.get()).map_err(|_| ())?;
    let wire = serde_json::json!({
        "jsonrpc": "2.0",
        "method": notification.method,
        "params": params,
    });
    let json = serde_json::to_string(&wire).map_err(|_| ())?;
    tx.send(json).await.map_err(|_| ())
}

/// Maximum number of times a question is re-delivered on the same connection
/// after the client's answer failed schema validation. Bounds the loop for a
/// client that keeps submitting invalid content.
pub(crate) const MAX_VALIDATION_REDELIVERIES: u32 = 5;

/// Terminate a pending elicitation that cannot be re-delivered any further.
///
/// Removal is generation-checked and atomic under the pending-map lock (see
/// `cancel_claimed_elicitation`), so a delivery re-claimed by another
/// connection is never cancelled. Returns the terminal outcome to report.
async fn cancel_unredeliverable_elicitation(
    agent: &crate::agent::AgentRuntime,
    recovery: &crate::control::elicitation_recovery::ElicitationRecoveryRegistry,
    session_id: &str,
    elicitation_id: &str,
    connection_id: &str,
    delivery_generation: u64,
) -> &'static str {
    match crate::elicitation::cancel_claimed_elicitation(
        agent,
        session_id,
        elicitation_id,
        connection_id,
        delivery_generation,
    )
    .await
    {
        crate::elicitation::ElicitationResolution::Resolved => {
            recovery.retire_session_if_idle(session_id, agent).await;
            "cancel"
        }
        crate::elicitation::ElicitationResolution::StaleDelivery => "superseded",
        crate::elicitation::ElicitationResolution::NotFound => "completed_elsewhere",
    }
}

/// Deliver a claimed permission interaction as a standard ACP
/// `session/request_permission` request and resolve the selected option through
/// the owning session.
///
/// Transport failure, disconnect, a client-side `cancelled` outcome and
/// malformed answers are *undelivered*: the interaction stays pending and is
/// re-delivered to the next eligible client. Only an explicitly selected option
/// resolves it.
pub(crate) async fn deliver_claimed_websocket_permission(
    agent: Arc<crate::agent::AgentRuntime>,
    claim: crate::elicitation::ClaimedElicitationDelivery,
    connection: ConnectionEventState,
) -> Result<(), Error> {
    let ConnectionEventState {
        conn_id: connection_id,
        tx,
        pending_requests,
        request_counter,
        connection_cancel,
        ..
    } = connection;
    let crate::elicitation::InteractionKind::Permission { request } = &claim.kind else {
        return Ok(());
    };
    let pending = send_websocket_request(
        &tx,
        &pending_requests,
        &request_counter,
        &connection_id,
        "session/request_permission",
        request,
    )
    .await?;

    tokio::spawn(async move {
        let mut claim = claim;
        let mut pending = pending;
        let mut redeliveries_left = MAX_VALIDATION_REDELIVERIES;
        loop {
            let value = match wait_for_websocket_elicitation_response(
                pending,
                pending_requests.clone(),
                connection_cancel.clone(),
            )
            .await
            {
                Ok(value) => value,
                Err(error) => {
                    log::warn!(
                        "WebSocket permission delivery ended without an answer: session_id={} permission_id={} error={}",
                        claim.session_id,
                        claim.elicitation_id,
                        error
                    );
                    return;
                }
            };
            let failure = match convert_permission_response_value(value) {
                Ok(None) => {
                    log::debug!(
                        "WebSocket permission request dismissed by client, staying pending: session_id={} permission_id={}",
                        claim.session_id,
                        claim.elicitation_id
                    );
                    return;
                }
                Ok(Some(response)) => {
                    match crate::elicitation::resolve_claimed_elicitation(
                        agent.as_ref(),
                        &claim.session_id,
                        &claim.elicitation_id,
                        &connection_id,
                        claim.delivery_generation,
                        response,
                    )
                    .await
                    {
                        // Resolved, superseded by another connection, or already
                        // decided elsewhere: this delivery is finished.
                        Ok(_) => return,
                        Err(error) => error,
                    }
                }
                Err(error) => error,
            };
            log::warn!(
                "WebSocket permission answer rejected, request stays pending: session_id={} permission_id={} error={}",
                claim.session_id,
                claim.elicitation_id,
                failure.message
            );
            if redeliveries_left == 0 {
                return;
            }
            redeliveries_left -= 1;
            let Some(next_claim) = crate::elicitation::claim_live_elicitation_delivery(
                agent.as_ref(),
                &claim.session_id,
                &claim.elicitation_id,
                &connection_id,
            )
            .await
            else {
                return;
            };
            let crate::elicitation::InteractionKind::Permission { request } = &next_claim.kind
            else {
                return;
            };
            match send_websocket_request(
                &tx,
                &pending_requests,
                &request_counter,
                &connection_id,
                "session/request_permission",
                request,
            )
            .await
            {
                Ok(next_pending) => {
                    pending = next_pending;
                    claim = next_claim;
                }
                Err(_) => return,
            }
        }
    });
    Ok(())
}

/// Claim and deliver every pending permission interaction of `session_id` that
/// `conn_id` does not already hold. Called when a connection attaches to a
/// session so a request raised while no client was attached is not lost.
pub(crate) async fn redeliver_pending_permissions(
    agent: &Arc<crate::agent::AgentRuntime>,
    session_id: &str,
    connection: &ConnectionEventState,
) {
    for permission_id in crate::elicitation::undelivered_permission_ids_for_session(
        agent.as_ref(),
        session_id,
        &connection.conn_id,
    )
    .await
    {
        let Some(claim) = crate::elicitation::claim_live_elicitation_delivery(
            agent.as_ref(),
            session_id,
            &permission_id,
            &connection.conn_id,
        )
        .await
        else {
            continue;
        };
        if let Err(error) =
            deliver_claimed_websocket_permission(agent.clone(), claim, connection.clone()).await
        {
            log::warn!("Failed to re-deliver pending permission {permission_id}: {error}");
            break;
        }
    }
}

/// Deliver every pending interaction the recovery attach just claimed for
/// `connection`, each through the sender that matches its kind.
///
/// A recovery attach claims permissions and form questions together. A
/// permission has no form to render, so it MUST go out as a standard
/// `session/request_permission`; sending it through the question sender would
/// fail to build a form and silently drop it, leaving the tool waiting.
pub(crate) async fn deliver_attached_interactions(
    agent: &Arc<crate::agent::AgentRuntime>,
    recovery: &crate::control::elicitation_recovery::ElicitationRecoveryRegistry,
    session_id: &str,
    connection: &ConnectionEventState,
) {
    for claim in crate::elicitation::claimed_elicitation_deliveries(
        agent.as_ref(),
        session_id,
        &connection.conn_id,
    )
    .await
    {
        let result = match claim.kind {
            crate::elicitation::InteractionKind::Permission { .. } => {
                deliver_claimed_websocket_permission(agent.clone(), claim, connection.clone()).await
            }
            _ => {
                deliver_claimed_websocket_elicitation(
                    agent.clone(),
                    recovery.clone(),
                    claim,
                    connection.clone(),
                )
                .await
            }
        };
        if let Err(error) = result {
            log::warn!("Failed to re-deliver attached interaction: {error}");
        }
    }
}

#[expect(
    clippy::excessive_nesting,
    reason = "baseline debt; split, do not copy"
)]
pub(crate) async fn deliver_claimed_websocket_elicitation(
    agent: Arc<crate::agent::AgentRuntime>,
    recovery: crate::control::elicitation_recovery::ElicitationRecoveryRegistry,
    claim: crate::elicitation::ClaimedElicitationDelivery,
    connection: ConnectionEventState,
) -> Result<(), Error> {
    let ConnectionEventState {
        conn_id: connection_id,
        tx,
        pending_requests,
        request_counter,
        connection_cancel,
        ..
    } = connection;
    let request = match create_elicitation_request(
        &claim.elicitation_id,
        claim.session_id.clone(),
        claim.form.message.clone(),
        claim.form.requested_schema.clone(),
        &claim.form.source,
    ) {
        Ok(request) => request,
        Err(error) => {
            log::warn!(
                "Cannot construct WebSocket elicitation request: session_id={} elicitation_id={} error={}",
                claim.session_id,
                claim.elicitation_id,
                error
            );
            return Ok(());
        }
    };
    let pending = send_websocket_request(
        &tx,
        &pending_requests,
        &request_counter,
        &connection_id,
        "elicitation/create",
        &request,
    )
    .await?;

    tokio::spawn(async move {
        let mut claim = claim;
        let mut pending = pending;
        let mut redeliveries_left = MAX_VALIDATION_REDELIVERIES;
        loop {
            let response = wait_for_websocket_elicitation_response(
                pending,
                pending_requests.clone(),
                connection_cancel.clone(),
            )
            .await
            .and_then(convert_elicitation_response_value);
            let response = match response {
                Ok(response) => response,
                Err(error) => {
                    log::warn!(
                        "WebSocket elicitation delivery ended without a user response: session_id={} elicitation_id={} error={}",
                        claim.session_id,
                        claim.elicitation_id,
                        error
                    );
                    return;
                }
            };
            let outcome = match response.action {
                crate::elicitation::ElicitationAction::Accept => "accept",
                crate::elicitation::ElicitationAction::Decline => "decline",
                crate::elicitation::ElicitationAction::Cancel => "cancel",
            };
            let terminal_outcome = match crate::elicitation::resolve_claimed_elicitation(
                agent.as_ref(),
                &claim.session_id,
                &claim.elicitation_id,
                &connection_id,
                claim.delivery_generation,
                response,
            )
            .await
            {
                Ok(crate::elicitation::ElicitationResolution::Resolved) => {
                    recovery
                        .retire_session_if_idle(&claim.session_id, agent.as_ref())
                        .await;
                    outcome
                }
                Ok(crate::elicitation::ElicitationResolution::StaleDelivery) => "superseded",
                Ok(crate::elicitation::ElicitationResolution::NotFound) => "completed_elsewhere",
                Err(error) => {
                    log::warn!(
                        "WebSocket elicitation response failed validation: session_id={} elicitation_id={} error={}",
                        claim.session_id,
                        claim.elicitation_id,
                        error.message
                    );
                    let _ = send_websocket_notification(
                        &tx,
                        crate::control::elicitation_recovery::ELICITATION_RECOVERY_VALIDATION_FAILED_NOTIFICATION,
                        &serde_json::json!({
                            "session_id": claim.session_id,
                            "elicitation_id": claim.elicitation_id,
                            "message": error.message,
                        }),
                    )
                    .await;

                    // The question is still pending agent-side. Re-deliver it
                    // (fresh JSON-RPC id, bumped generation, same stable
                    // elicitation id) so the user can correct the answer
                    // instead of leaving the tool waiting forever.
                    if redeliveries_left == 0 {
                        // Retry budget exhausted: terminate the pending
                        // question so the waiting tool is not left hanging.
                        cancel_unredeliverable_elicitation(
                            agent.as_ref(),
                            &recovery,
                            &claim.session_id,
                            &claim.elicitation_id,
                            &connection_id,
                            claim.delivery_generation,
                        )
                        .await
                    } else {
                        redeliveries_left -= 1;
                        let Some(next_claim) = recovery
                            .claim_live_delivery(
                                &connection_id,
                                &claim.session_id,
                                &claim.elicitation_id,
                                agent.as_ref(),
                            )
                            .await
                        else {
                            return;
                        };
                        match create_elicitation_request(
                            &next_claim.elicitation_id,
                            next_claim.session_id.clone(),
                            next_claim.form.message.clone(),
                            next_claim.form.requested_schema.clone(),
                            &next_claim.form.source,
                        ) {
                            Err(error) => {
                                log::warn!(
                                    "Cannot rebuild elicitation request for re-delivery: session_id={} elicitation_id={} error={}",
                                    next_claim.session_id,
                                    next_claim.elicitation_id,
                                    error
                                );
                                let outcome = cancel_unredeliverable_elicitation(
                                    agent.as_ref(),
                                    &recovery,
                                    &next_claim.session_id,
                                    &next_claim.elicitation_id,
                                    &connection_id,
                                    next_claim.delivery_generation,
                                )
                                .await;
                                claim = next_claim;
                                outcome
                            }
                            Ok(request) => {
                                match send_websocket_request(
                                    &tx,
                                    &pending_requests,
                                    &request_counter,
                                    &connection_id,
                                    "elicitation/create",
                                    &request,
                                )
                                .await
                                {
                                    Ok(next_pending) => {
                                        claim = next_claim;
                                        pending = next_pending;
                                        continue;
                                    }
                                    Err(error) => {
                                        // Connection is gone; the question stays
                                        // pending for recovery on another one.
                                        log::warn!(
                                            "Failed to re-deliver elicitation after validation failure: session_id={} elicitation_id={} error={}",
                                            next_claim.session_id,
                                            next_claim.elicitation_id,
                                            error
                                        );
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
            };
            let _ = send_websocket_notification(
                &tx,
                crate::control::elicitation_recovery::ELICITATION_RECOVERY_COMPLETED_NOTIFICATION,
                &serde_json::json!({
                    "session_id": claim.session_id,
                    "elicitation_id": claim.elicitation_id,
                    "outcome": terminal_outcome,
                }),
            )
            .await;
            return;
        }
    });
    Ok(())
}

/// Run a standalone WebSocket ACP server.
///
/// This starts a WebSocket server that implements the Agent Client Protocol.
/// The server is standalone (no dashboard UI) and can be used as a pure ACP endpoint.
///
/// # Arguments
///
/// * `agent` - The QueryMTAgent instance to serve
/// * `addr` - The address to bind to (e.g., "127.0.0.1:3030")
///
/// # Example
///
/// ```rust,no_run
/// use querymt_agent::api::Agent;
/// use querymt_agent::acp::websocket::serve_websocket;
///
/// # async fn example() -> anyhow::Result<()> {
/// let agent = Agent::builder()
///     .provider("anthropic", "claude-sonnet-4-20250514")
///     .cwd("/tmp")
///     .tools(["read_tool", "write_file", "shell"])
///     .build()
///     .await?;
///
/// println!("Starting WebSocket ACP server on ws://127.0.0.1:3030/acp/ws");
/// serve_websocket(agent.inner(), "127.0.0.1:3030").await?;
/// # Ok(())
/// # }
/// ```
///
/// # Graceful Shutdown
///
/// The server handles SIGTERM and SIGINT (Ctrl+C) for graceful shutdown.
/// Active connections are gracefully closed before exit.
pub async fn serve_websocket(
    agent: Arc<crate::agent::AgentRuntime>,
    addr: &str,
) -> anyhow::Result<()> {
    log::info!("Starting standalone WebSocket ACP server on {}", addr);

    let app = router(agent);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    log::info!("WebSocket ACP server listening on ws://{}/acp/ws", addr);
    log::info!("Press Ctrl+C to stop");

    // Run with graceful shutdown
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown::signal())
    .await?;

    log::info!("WebSocket ACP server shutdown complete");
    Ok(())
}

/// WebSocket upgrade handler mounted at the canonical ACP endpoint.
pub(crate) fn router(agent: Arc<crate::agent::AgentRuntime>) -> Router {
    Router::new().nest("/acp", websocket_router(WsServerState::new(agent)))
}

#[cfg(feature = "dashboard-server")]
pub(crate) fn same_origin_router(agent: Arc<crate::agent::AgentRuntime>) -> Router {
    Router::new().nest(
        "/acp",
        websocket_router(WsServerState::new(agent))
            .route_layer(axum::middleware::from_fn(enforce_same_origin)),
    )
}

#[cfg(feature = "dashboard-server")]
async fn enforce_same_origin(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if !has_allowed_websocket_origin(request.headers()) {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

fn websocket_router(state: WsServerState) -> Router {
    Router::new()
        .route("/ws", get(websocket_handler))
        .with_state(state)
}

async fn websocket_handler(
    ws: WebSocketUpgrade,
    State(state): State<WsServerState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
) -> Response {
    let secure_recovery_transport = is_loopback_websocket_peer(Some(peer));
    ws.max_frame_size(JSON_FRAME_LIMIT)
        .max_message_size(JSON_FRAME_LIMIT)
        .on_upgrade(move |socket| {
            handle_websocket_connection(socket, state, secure_recovery_transport)
        })
        .into_response()
}

pub(crate) fn is_loopback_websocket_peer(peer: Option<std::net::SocketAddr>) -> bool {
    peer.is_some_and(|peer| peer.ip().is_loopback())
}

#[cfg(any(feature = "dashboard-server", test))]
pub(crate) fn has_allowed_websocket_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        // Non-browser ACP clients do not send Origin.
        return true;
    };
    let Some(origin) = origin
        .to_str()
        .ok()
        .and_then(|origin| origin.parse::<axum::http::Uri>().ok())
    else {
        return false;
    };
    if matches!(
        origin.scheme_str(),
        Some("moz-extension" | "chrome-extension" | "safari-web-extension")
    ) {
        return true;
    }
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
    else {
        return false;
    };
    matches!(origin.scheme_str(), Some("http" | "https"))
        && origin
            .authority()
            .is_some_and(|authority| authority.as_str().eq_ignore_ascii_case(host))
}

/// Handle a WebSocket connection lifecycle
async fn handle_websocket_connection(
    mut socket: WebSocket,
    state: WsServerState,
    secure_recovery_transport: bool,
) {
    let conn_id = Uuid::new_v4().to_string();
    log::info!("New WebSocket connection: {}", conn_id);
    state
        .elicitation_recovery
        .register_connection(conn_id.clone(), secure_recovery_transport)
        .await;

    let (tx, data, control, mut writer) = JsonWriter::new();
    let pending_requests: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let request_counter = Arc::new(AtomicU64::new(1));
    let connection_cancel = CancellationToken::new();
    let (bridge_tx, bridge_rx) = mpsc::channel::<ClientBridgeMessage>(100);
    let session_bridge = ClientBridgeSender::for_connection(bridge_tx, conn_id.clone());
    state
        .connection_bridges
        .lock()
        .await
        .insert(conn_id.clone(), session_bridge.clone());

    let connection = ConnectionEventState {
        conn_id: conn_id.clone(),
        tx: tx.clone(),
        pending_requests: pending_requests.clone(),
        forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
        request_counter: request_counter.clone(),
        connection_cancel: connection_cancel.clone(),
        delivery: crate::acp::delivery::ConnectionDelivery::new(
            Some(state.agent.config.event_sink.journal().clone()),
            connection_cancel.clone(),
        ),
    };
    // Negotiated Preview capabilities and event projection are connection-local.
    let translator = Arc::new(StdMutex::new(AcpLiveEventTranslator::new()));
    let session_load = Arc::new(StdMutex::new(
        crate::acp::shared::AcpSessionLoadPreferences::default(),
    ));
    spawn_event_forwarders(state.clone(), connection.clone(), translator.clone());
    let bridge_task = tokio::spawn(run_websocket_bridge(
        bridge_rx,
        tx,
        pending_requests.clone(),
        request_counter,
        conn_id.clone(),
        connection_cancel.clone(),
    ));
    let native = NativeJsonConnection::new(&connection, data, control);
    let receive = async {
        while let Some(result) = poll_fn(|cx| {
            if writer.poll_websocket(Pin::new(&mut socket), cx).is_ready() {
                return Poll::Ready(None);
            }
            // Continue reading responses while the writer is stalled.
            Pin::new(&mut socket).poll_next(cx)
        })
        .await
        {
            match result {
                Ok(Message::Text(text)) => match serde_json::from_str(&text) {
                    Ok(inbound) => {
                        native
                            .receive(inbound, &state, || RpcDispatchContext {
                                session_hooks: None,
                                session_bridge: Some(session_bridge.clone()),
                                elicitation_recovery: Some(state.elicitation_recovery.clone()),
                                translator: Some(translator.clone()),
                                session_load: Some(session_load.clone()),
                                delivery: Some(connection.delivery.clone()),
                            })
                            .await
                    }
                    Err(_) => log::debug!("Invalid WebSocket ACP frame"),
                },
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => {}
            }
        }
    };
    tokio::select! {
        biased;
        _ = connection_cancel.cancelled() => {},
        _ = receive => {},
    }
    connection_cancel.cancel();
    drop(writer);
    drop(socket);
    bridge_task.abort();
    let _ = bridge_task.await;
    native.shutdown().await;
    cancel_pending_websocket_requests(&pending_requests).await;
    state
        .elicitation_recovery
        .remove_connection(&conn_id, state.agent.as_ref())
        .await;
    reconcile_websocket_disconnect(&state, &conn_id).await;
    log::info!("WebSocket connection closed: {}", conn_id);
}

async fn session_reconciliation_lock(state: &WsServerState, session_id: &str) -> Arc<Mutex<()>> {
    let mut locks = state.session_reconciliation_locks.lock().await;
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(session_id).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(session_id.to_string(), Arc::downgrade(&lock));
    lock
}

pub(crate) async fn reconcile_websocket_disconnect(state: &WsServerState, conn_id: &str) {
    let connection_state = state
        .connection_bridges
        .lock()
        .await
        .remove(conn_id)
        .and_then(|bridge| bridge.connection_state());
    let _attachment_guard = match connection_state.as_ref() {
        Some(connection_state) => Some(connection_state.lock_attachment().await),
        None => None,
    };
    if let Some(connection_state) = connection_state.as_ref() {
        connection_state.deactivate();
    }

    let session_ids = state
        .session_owners
        .lock()
        .await
        .iter()
        .filter(|(_, subscribers)| subscribers.contains(conn_id))
        .map(|(session_id, _)| session_id.clone())
        .collect::<Vec<_>>();

    for session_id in session_ids {
        let session_lock = session_reconciliation_lock(state, &session_id).await;
        let guard = session_lock.lock().await;
        let fallback_bridge = {
            let live_bridges = state.connection_bridges.lock().await;
            let mut owners = state.session_owners.lock().await;
            let fallback = owners.get_mut(&session_id).and_then(|subscribers| {
                subscribers.remove(conn_id);
                subscribers
                    .iter()
                    .find_map(|subscriber| live_bridges.get(subscriber).cloned())
            });
            if owners.get(&session_id).is_some_and(HashSet::is_empty) {
                owners.remove(&session_id);
            }
            fallback
        };
        state
            .session_owners
            .forget_interaction_owner(&session_id, conn_id)
            .await;
        if let Some(owner) = state.session_owners.interaction_owner(&session_id).await {
            state
                .elicitation_recovery
                .authorize_live_owner(
                    &state.session_owners,
                    &owner,
                    &session_id,
                    state.agent.as_ref(),
                )
                .await;
        }

        let cleared = state
            .agent
            .clear_session_bridge(&session_id, Arc::from(conn_id))
            .await;
        if cleared
            && let Some(fallback_bridge) = fallback_bridge
            && let Err(err) = state
                .agent
                .set_session_bridge(&session_id, fallback_bridge)
                .await
        {
            log::debug!("Failed to restore ACP bridge for session {session_id}: {err}");
        }
        drop(guard);
    }
}

/// Spawn event forwarders that subscribe to event buses and forward events to the client.
///
/// For each event source (agent event bus), this spawns a task that:
/// 1. Subscribes to the event bus
/// 2. Filters events owned by this connection
/// 3. Translates events to JSON-RPC notifications
/// 4. Sends notifications to the client via the mpsc channel
#[derive(Clone)]
pub(crate) struct ConnectionEventState {
    pub(crate) conn_id: String,
    pub(crate) tx: JsonSender,
    pub(crate) pending_requests: PendingWsRequestMap,
    pub(crate) forwarded_elicitations: Arc<Mutex<HashSet<(String, String)>>>,
    pub(crate) request_counter: Arc<AtomicU64>,
    pub(crate) connection_cancel: CancellationToken,
    /// Per-session delivered position of this connection: dedups, recovers
    /// lag/gaps from the journal and backs the prompt-response wait.
    pub(crate) delivery: Arc<crate::acp::delivery::ConnectionDelivery>,
}

fn spawn_global_notification_forwarders(state: WsServerState, connection: ConnectionEventState) {
    let mut notifications = state.agent.subscribe_ext_notifications();
    let tx = connection.tx.clone();
    let cancel = connection.connection_cancel.clone();
    tokio::spawn(async move {
        loop {
            let notification = tokio::select! {
                _ = cancel.cancelled() => break,
                result = notifications.recv() => match result {
                    Ok(notification) => notification,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // A skipped `querymt/models/changed` would leave this
                        // client's catalog stale for good: announce it again
                        // (a spurious one only costs the client a re-read).
                        let params = querymt_agent_providers::ModelsChangedNotification {
                            reason: querymt_agent_providers::MODELS_CHANGED_REASON_REFRESH_COMPLETED
                                .to_string(),
                        };
                        if send_websocket_notification(
                            &tx,
                            crate::acp::shared::QMT_NOTIFICATION_MODELS_CHANGED,
                            &params,
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
            };
            if send_websocket_ext_notification(&tx, notification)
                .await
                .is_err()
            {
                break;
            }
        }
    });

    // Plan changes of sessions this connection does not follow (session list).
    let plans_tx = connection.tx.clone();
    tokio::spawn(querymt_agent_acp::plans::announce_session_plans(
        state.agent.config.event_sink.fanout().subscribe(),
        connection.connection_cancel.clone(),
        state.agent.config.storage.view_store(),
        move |notification| {
            let tx = plans_tx.clone();
            async move {
                send_websocket_ext_notification(&tx, notification)
                    .await
                    .is_ok()
            }
        },
    ));

    // `querymt/models/changed` reaches this connection through the broadcast
    // above: the agent announces catalog refreshes once for every transport,
    // and the forwarder re-announces it when it lags.

    #[cfg(feature = "remote")]
    if let Some(mesh) = state.agent.mesh() {
        let mut peer_events = mesh.subscribe_peer_events();
        let tx = connection.tx;
        let cancel = connection.connection_cancel;
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    _ = cancel.cancelled() => break,
                    result = peer_events.recv() => match result {
                        Ok(event) => event,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    },
                };
                let result = match event {
                    crate::agent::remote::mesh::PeerEvent::Discovered(peer_id) => {
                        let params = querymt_agent_protocol_types::mesh_notifications::MeshNodesChangedNotification {
                            peer_id: peer_id.to_string(),
                            change: "discovered".to_string(),
                        };
                        send_websocket_notification(
                            &tx,
                            crate::acp::shared::QMT_NOTIFICATION_MESH_NODES_CHANGED,
                            &params,
                        )
                        .await
                    }
                    crate::agent::remote::mesh::PeerEvent::Expired(peer_id) => {
                        let params = querymt_agent_protocol_types::mesh_notifications::MeshPeerExpiredNotification {
                            peer_id: peer_id.to_string(),
                        };
                        send_websocket_notification(
                            &tx,
                            crate::acp::shared::QMT_NOTIFICATION_MESH_PEER_EXPIRED,
                            &params,
                        )
                        .await
                    }
                    _ => continue,
                };
                if result.is_err() {
                    break;
                }
            }
        });
    }
}

pub(crate) fn spawn_event_forwarders(
    state: WsServerState,
    connection: ConnectionEventState,
    translator: Arc<StdMutex<AcpLiveEventTranslator>>,
) {
    spawn_global_notification_forwarders(state.clone(), connection.clone());
    // Every member is built on the root's event stream: one subscription.
    let mut events = state.event_source.subscribe();
    tokio::spawn(async move {
        let connection_cancel = connection.connection_cancel.clone();
        let delivery = connection.delivery.clone();
        loop {
            let batch = tokio::select! {
                _ = connection_cancel.cancelled() => break,
                _ = delivery.released_load() => {
                    if forward_released_loads(&state, &connection, &translator).await {
                        continue;
                    }
                    break;
                }
                result = events.recv() => match result {
                    Ok(event) => delivery.admit(event).await,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        // Recover the missed durable range from the journal and
                        // keep going; a lag must never end the connection's
                        // session updates.
                        log::warn!(
                            "WebSocket event forwarder lagged: conn_id={} skipped={skipped}",
                            connection.conn_id
                        );
                        let recovered = delivery.recover_after_lag().await;
                        let keep_going =
                            forward_admitted(&state, &connection, &translator, recovered).await;
                        delivery.finish_lag_recovery();
                        if !keep_going
                            || !refresh_session_observations(&state, &connection, &translator)
                                .await
                        {
                            break;
                        }
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
            };
            if !forward_admitted(&state, &connection, &translator, batch).await {
                break;
            }
        }
    });
}

/// Deliver what finished loads held back: the current run state and the
/// in-flight text first, then the held events the load's answer does not
/// contain, in order.
async fn forward_released_loads(
    state: &WsServerState,
    connection: &ConnectionEventState,
    translator: &Arc<StdMutex<AcpLiveEventTranslator>>,
) -> bool {
    for released in connection.delivery.take_released() {
        let (state_update, updates) = translator
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .released_load_prelude(&released.session_id, released.inflight.as_ref());
        if let Some(update) = state_update {
            let json =
                serde_json::to_string(&crate::acp::shared::state_update_notification(&update))
                    .unwrap_or_default();
            if connection.tx.send(json).await.is_err() {
                return false;
            }
        }
        for update in updates {
            let json = serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {"sessionId": released.session_id, "update": update},
            })
            .to_string();
            if connection.tx.send(json).await.is_err() {
                return false;
            }
        }
        if !forward_admitted(state, connection, translator, released.events).await {
            return false;
        }
    }
    true
}

async fn refresh_session_observations(
    state: &WsServerState,
    connection: &ConnectionEventState,
    translator: &Arc<StdMutex<AcpLiveEventTranslator>>,
) -> bool {
    let refresh = async {
        let session_ids: Vec<_> = state
            .session_owners
            .lock()
            .await
            .iter()
            .filter(|(_, owners)| owners.contains(&connection.conn_id))
            .map(|(id, _)| id.clone())
            .collect();
        let (mut notifications, updates) = crate::acp::shared::current_session_observations(
            &state.agent,
            &session_ids,
            &state.event_source,
        )
        .await;
        let stage_updates = translator
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .restore_delegation_observations(&updates);
        notifications.extend(
            updates
                .into_iter()
                .map(crate::acp::shared::delegation_update_notification),
        );
        for notification in notifications {
            let session_id = notification["params"]["session_id"]
                .as_str()
                .or_else(|| notification["params"]["sessionId"].as_str())
                .unwrap_or_default();
            if !state
                .session_owners
                .lock()
                .await
                .get(session_id)
                .is_some_and(|owners| owners.contains(&connection.conn_id))
            {
                continue;
            }
            if connection.tx.send(notification.to_string()).await.is_err() {
                return false;
            }
        }
        // A lagged stream also drops the ephemeral rewind hint; the stored
        // plans say what the connection missed. The pre-child stages changed
        // meanwhile go first.
        let plans =
            crate::acp::shared::reconcile_session_plans(&state.agent, &session_ids, translator)
                .await;
        for (session_id, update) in stage_updates.into_iter().chain(plans) {
            let json = serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {"sessionId": session_id, "update": update},
            })
            .to_string();
            if connection.tx.send(json).await.is_err() {
                return false;
            }
        }
        true
    };
    tokio::select! {
        biased;
        _ = connection.connection_cancel.cancelled() => false,
        keep_going = refresh => keep_going,
    }
}

/// Forward admitted events in order; each event's delivered position advances
/// once it was handled (the guard drops after the notification is queued).
async fn forward_admitted(
    state: &WsServerState,
    connection: &ConnectionEventState,
    translator: &Arc<StdMutex<AcpLiveEventTranslator>>,
    batch: Vec<crate::acp::delivery::Admitted>,
) -> bool {
    for admitted in batch {
        // A load in progress holds the event; a finished load's answer may
        // already contain it.
        let Some(admitted) = connection.delivery.intercept(admitted) else {
            continue;
        };
        let crate::acp::delivery::Admitted { event, guard } = admitted;
        let keep_going = forward_session_event(state, connection, translator, event).await;
        drop(guard);
        if !keep_going {
            return false;
        }
    }
    true
}

/// Forward one live event to a WebSocket connection.
///
/// Returns `false` when the connection can no longer be served and the
/// forwarder should stop.
#[expect(clippy::too_many_lines, reason = "baseline debt; split, do not copy")]
pub(super) async fn forward_session_event(
    state: &WsServerState,
    connection: &ConnectionEventState,
    translator: &Arc<StdMutex<AcpLiveEventTranslator>>,
    event: Arc<crate::events::EventEnvelope>,
) -> bool {
    if matches!(
        event.kind(),
        crate::events::AgentEventKind::RunCompleted { .. }
            | crate::events::AgentEventKind::ToolCallEnd { .. }
            | crate::events::AgentEventKind::Cancelled
    ) {
        state
            .elicitation_recovery
            .retire_session_if_idle(event.session_id(), state.agent.as_ref())
            .await;
    }
    if !is_event_owned(&state.session_owners, &connection.conn_id, &event).await {
        return true;
    }

    // Run state first: it orders with the session updates of the same run and
    // is derived from every event, including the waits handled below.
    let state_update = translator
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .translate_state_update(&event);
    if let Some(update) = state_update {
        let json = serde_json::to_string(&crate::acp::shared::state_update_notification(&update))
            .unwrap_or_default();
        if connection.tx.send(json).await.is_err() {
            return false;
        }
    }

    if matches!(
        event.kind(),
        crate::events::AgentEventKind::ElicitationRequested { .. }
            | crate::events::AgentEventKind::PermissionRequested {
                request: Some(_),
                ..
            }
    ) && !state
        .session_owners
        .owns_interactions(event.session_id(), &connection.conn_id)
        .await
    {
        return true;
    }

    if matches!(
        event.kind(),
        crate::events::AgentEventKind::ElicitationRequested { .. }
            | crate::events::AgentEventKind::PermissionRequested {
                request: Some(_),
                ..
            }
    ) {
        // The ownership check can elect a fallback. Keep its recovery access in
        // sync before issue/claim, just as for an explicit input handoff.
        state
            .elicitation_recovery
            .authorize_live_owner(
                &state.session_owners,
                &connection.conn_id,
                event.session_id(),
                state.agent.as_ref(),
            )
            .await;
    }

    if let crate::events::AgentEventKind::ElicitationRequested {
        elicitation_id,
        session_id,
        ..
    } = event.kind()
    {
        let key = (session_id.clone(), elicitation_id.clone());
        // Reserve against concurrent forwarders; failed claims/deliveries must
        // release the reservation so a later attempt is not suppressed.
        if !connection
            .forwarded_elicitations
            .lock()
            .await
            .insert(key.clone())
        {
            return true;
        }

        if let Some(resume_authority) = state
            .elicitation_recovery
            .issue_for_session(&connection.conn_id, session_id, state.agent.as_ref())
            .await
        {
            let notification =
                crate::control::elicitation_recovery::ElicitationRecoveryAuthorityNotification {
                    version: crate::control::elicitation_recovery::ELICITATION_RECOVERY_VERSION,
                    session_id: session_id.clone(),
                    resume_authority,
                };
            if send_websocket_notification(
                &connection.tx,
                crate::control::elicitation_recovery::ELICITATION_RECOVERY_AUTHORITY_NOTIFICATION,
                &notification,
            )
            .await
            .is_err()
            {
                connection.forwarded_elicitations.lock().await.remove(&key);
                return false;
            }
        }

        let Some(claim) = state
            .elicitation_recovery
            .claim_live_delivery(
                &connection.conn_id,
                session_id,
                elicitation_id,
                state.agent.as_ref(),
            )
            .await
        else {
            connection.forwarded_elicitations.lock().await.remove(&key);
            log::debug!(
                "WebSocket elicitation not claimed: session_id={session_id} elicitation_id={elicitation_id} connection_id={}",
                connection.conn_id
            );
            return true;
        };
        if let Err(error) = deliver_claimed_websocket_elicitation(
            state.agent.clone(),
            state.elicitation_recovery.clone(),
            claim,
            connection.clone(),
        )
        .await
        {
            connection.forwarded_elicitations.lock().await.remove(&key);
            log::warn!(
                "Failed to deliver WebSocket elicitation: session_id={} elicitation_id={} error={}",
                session_id,
                elicitation_id,
                error
            );
            return false;
        }
        return true;
    }

    if let crate::events::AgentEventKind::PermissionRequested {
        permission_id,
        request: Some(_),
        ..
    } = event.kind()
    {
        let session_id = event.session_id().to_string();
        let key = (session_id.clone(), permission_id.clone());
        // Reserve against concurrent forwarders; failed claims/deliveries must
        // release the reservation so a later attempt is not suppressed.
        if !connection
            .forwarded_elicitations
            .lock()
            .await
            .insert(key.clone())
        {
            return true;
        }

        // A permission-only session must be recoverable after a reconnect just
        // like a pending question, so issue the resume authority here too.
        if let Some(resume_authority) = state
            .elicitation_recovery
            .issue_for_session(&connection.conn_id, &session_id, state.agent.as_ref())
            .await
        {
            let notification =
                crate::control::elicitation_recovery::ElicitationRecoveryAuthorityNotification {
                    version: crate::control::elicitation_recovery::ELICITATION_RECOVERY_VERSION,
                    session_id: session_id.clone(),
                    resume_authority,
                };
            if send_websocket_notification(
                &connection.tx,
                crate::control::elicitation_recovery::ELICITATION_RECOVERY_AUTHORITY_NOTIFICATION,
                &notification,
            )
            .await
            .is_err()
            {
                connection.forwarded_elicitations.lock().await.remove(&key);
                return false;
            }
        }

        let Some(claim) = state
            .elicitation_recovery
            .claim_live_delivery(
                &connection.conn_id,
                &session_id,
                permission_id,
                state.agent.as_ref(),
            )
            .await
        else {
            connection.forwarded_elicitations.lock().await.remove(&key);
            log::debug!(
                "WebSocket permission not claimed: session_id={session_id} permission_id={permission_id} connection_id={}",
                connection.conn_id
            );
            return true;
        };
        if let Err(error) =
            deliver_claimed_websocket_permission(state.agent.clone(), claim, connection.clone())
                .await
        {
            connection.forwarded_elicitations.lock().await.remove(&key);
            log::warn!(
                "Failed to deliver WebSocket permission request: session_id={session_id} permission_id={permission_id} error={error}"
            );
            return false;
        }
        return true;
    }

    let notifications = translator
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .translate_notifications(&event);
    for notification in notifications {
        let json = serde_json::to_string(&notification).unwrap_or_default();
        if connection.tx.send(json).await.is_err() {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod json_writer_tests {
    use super::*;
    use crate::acp::protocol::{McpRequestId, McpServerAcpId};
    use querymt_agent_acp::native_mcp::encode_request;
    use querymt_agent_kernel::agent::native_mcp::NativeMcpMethod;
    use serde_json::json;
    use tokio::time::timeout;
    use tokio_util::sync::PollSender;
    use tokio_util::task::AbortOnDropHandle;

    async fn stalled_writer(embedded: bool) {
        let (tx, data, control, mut writer) = JsonWriter::new();
        let lifetime = CancellationToken::new();
        let edge = ConnectionEventState {
            conn_id: "test".into(),
            tx,
            pending_requests: Default::default(),
            forwarded_elicitations: Default::default(),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: lifetime.clone(),
            delivery: crate::acp::delivery::ConnectionDelivery::new(None, lifetime),
        };
        let native = NativeJsonConnection::new(&edge, data.clone(), control.clone());
        let (wire, mut rx) = mpsc::channel(1);
        let _writer = AbortOnDropHandle::new(tokio::spawn(async move {
            if embedded {
                writer.embedded(wire).await;
            } else {
                let sink = futures_util::SinkExt::with(PollSender::new(wire), |frame| async move {
                    Ok::<_, tokio_util::sync::PollSendError<String>>(match frame {
                        Message::Text(json) => json.to_string(),
                        other => panic!("expected text, got {other:?}"),
                    })
                });
                let mut sink = std::pin::pin!(sink);
                poll_fn(|cx| writer.poll_websocket(sink.as_mut(), cx))
                    .await
                    .unwrap();
            }
        }));
        let read = |json: String| serde_json::from_str::<Value>(&json).unwrap();
        let request = |logical: &str| {
            encode_request(
                McpServerAcpId::new("provider"),
                McpRequestId::new(logical),
                NativeMcpMethod::Discover,
                Default::default(),
                None,
                None,
            )
        };
        let spawn = |logical: &str, cancel: CancellationToken| {
            let link = native.link.clone();
            let req = request(logical);
            AbortOnDropHandle::new(tokio::spawn(async move { link.request(req, cancel).await }))
        };
        let sent_cancel = CancellationToken::new();
        let sent = spawn("sent", sent_cancel.clone());
        let outbound = read(rx.recv().await.unwrap());
        assert_eq!(outbound["params"]["requestId"], "sent");

        let permission = send_websocket_request(
            &edge.tx,
            &edge.pending_requests,
            &edge.request_counter,
            &edge.conn_id,
            "session/request_permission",
            &json!({}),
        )
        .await
        .unwrap();
        while rx.is_empty() {
            tokio::task::yield_now().await;
        }
        let queued_cancel = CancellationToken::new();
        let queued = spawn("queued", queued_cancel.clone());
        while data.capacity() == JSON_DATA_CAPACITY {
            tokio::task::yield_now().await;
        }
        let marker = "{\"data\":true}";
        while data.try_send(marker.to_owned().into()).is_ok() {}
        assert!(matches!(
            native
                .link
                .request(request("excess"), CancellationToken::new())
                .await,
            Err(NativeMcpFailure::Overloaded)
        ));
        assert_eq!(edge.pending_requests.lock().await.len(), 3);

        sent_cancel.cancel();
        assert!(matches!(
            sent.await.unwrap(),
            Err(NativeMcpFailure::Cancelled)
        ));
        queued_cancel.cancel(); // The writer may wake before this operation's worker.
        let permission_frame = read(rx.recv().await.unwrap());
        assert_eq!(permission_frame["method"], "session/request_permission");
        assert!(
            route_websocket_response(
                &edge.pending_requests,
                permission_frame["id"].clone(),
                Some(json!({"outcome": "test"})),
                None
            )
            .await
        );
        assert_eq!(
            permission.response_rx.await.unwrap().unwrap(),
            json!({"outcome": "test"})
        );
        let cancel = read(rx.recv().await.unwrap());
        assert_eq!(cancel["method"], "$/cancel_request");
        assert_eq!(cancel["params"]["requestId"], outbound["id"]);
        assert!(matches!(
            queued.await.unwrap(),
            Err(NativeMcpFailure::Cancelled)
        ));
        for _ in 1..JSON_DATA_CAPACITY {
            assert_eq!(rx.recv().await.as_deref(), Some(marker));
        }
        assert_eq!(data.capacity(), JSON_DATA_CAPACITY);
        assert_eq!(control.capacity(), JSON_CONTROL_CAPACITY);
        assert!(edge.pending_requests.lock().await.is_empty());
    }

    #[tokio::test]
    async fn saturated_consumer_releases_capacity_rejects_oversized_replay() {
        let rig = querymt_agent_kernel::test_utils::mcp_resume_rig::Rig::new(&[]).await;
        let (_, data, _, writer) = JsonWriter::new();
        let output = crate::acp::shared::RpcDispatchOutput {
            notifications: vec![json!({"payload": "x".repeat(JSON_FRAME_LIMIT)})],
            response: None,
            notify_before_response: true,
            load_release: None,
        };
        let cancel = CancellationToken::new();
        queue_rpc_output_with_frames(
            rig.handle.as_ref(),
            &data,
            output,
            |json| NativeJsonConnection::notification_frame(&cancel, json),
            |_, _| unreachable!(),
        )
        .await;
        assert!(cancel.is_cancelled());
        assert!(
            writer.data.is_empty(),
            "oversized replay entered data queue"
        );
    }

    #[tokio::test]
    async fn saturated_consumer_releases_capacity_after_callback_read() {
        let (tx, _, _, mut writer) = JsonWriter::new();
        let pending = PendingWsRequestMap::default();
        let counter = AtomicU64::new(1);
        let send = || send_websocket_request(&tx, &pending, &counter, "test", "callback", &());
        let mut unread = Vec::new();
        for _ in 0..JSON_CALLBACK_CAPACITY {
            unread.push(send().await.unwrap());
            let frame = writer.data.recv().await.unwrap();
            let id = serde_json::from_str::<Value>(&frame.json).unwrap()["id"].take();
            assert!(route_websocket_response(&pending, id, Some(json!({})), None).await);
        }
        assert!(send().await.is_err(), "unread replies still occupy slots");
        unread.pop().unwrap().response_rx.await.unwrap().unwrap();
        assert!(send().await.is_ok());
    }

    #[tokio::test]
    async fn saturated_consumer_releases_capacity_at_websocket_writer() {
        timeout(Duration::from_secs(5), stalled_writer(false))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn saturated_consumer_releases_capacity_at_embedded_writer() {
        timeout(Duration::from_secs(5), stalled_writer(true))
            .await
            .unwrap();
    }
}
