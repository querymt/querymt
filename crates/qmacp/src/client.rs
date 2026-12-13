use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use agent_client_protocol::{
    JsonRpcMessage, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, UntypedMessage,
    schema::ProtocolVersion, v1::schema as acp,
};
use anyhow::Result;
use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, mpsc};

use crate::events;
use crate::options::{CHANNEL_TEXT_LIMIT, ClientOptions, Events};
use crate::policy::{self, PermissionPolicy};
use crate::rpc::{
    Answered, Diagnostics, InboundHandler, Outgoing, Peer, PeerConfig, Responder, error_reply,
};
use crate::transport::Transport;
use crate::transport::websocket::{self, WebSocketOptions};

const DEFAULT_PROMPT_TIMEOUT: Duration = Duration::from_secs(10 * 60);

pub use crate::rpc::{RpcError, RpcResponseError};

/// The compact `cursor` events announced on this connection, per session.
type AnnouncedCursors = Arc<Mutex<HashMap<String, Vec<Value>>>>;

/// Remembers an announced cursor once: a replay and a live announcement of the
/// same anchor carry the same id.
async fn record_cursor(cursors: &Mutex<HashMap<String, Vec<Value>>>, event: &Value) {
    let (Some(session_id), Some(cursor_id)) =
        (event["sessionId"].as_str(), event["cursorId"].as_str())
    else {
        return;
    };
    let mut cursors = cursors.lock().await;
    let known = cursors.entry(session_id.to_owned()).or_default();
    if !known
        .iter()
        .any(|known| known["cursorId"].as_str() == Some(cursor_id))
    {
        known.push(event.clone());
    }
}

#[derive(Default)]
struct AssistantText {
    session_id: Option<String>,
    text: String,
    truncated: bool,
    limit: Option<usize>,
}

impl AssistantText {
    fn observe(&mut self, event: &Value) {
        if self.truncated
            || !self
                .session_id
                .as_deref()
                .is_some_and(|id| event["sessionId"].as_str() == Some(id))
        {
            return;
        }
        events::observe_assistant_text(&mut self.text, event);
        if let Some(limit) = self.limit
            && self.text.len() > limit
        {
            let mut end = limit;
            while !self.text.is_char_boundary(end) {
                end -= 1;
            }
            self.text.truncate(end);
            self.truncated = true;
        }
    }
}

/// Records that the reader of stdout has gone, so long-running loops can stop.
#[derive(Default)]
struct OutputGate {
    closed: std::sync::atomic::AtomicBool,
    notify: tokio::sync::Notify,
}

impl OutputGate {
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    async fn wait_closed(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is_closed() {
                return;
            }
            notified.await;
        }
    }
}

#[derive(Clone)]
enum EventSink {
    Cli { stream: bool, gate: Arc<OutputGate> },
    Channel(mpsc::Sender<Value>, Arc<OutputGate>),
}

impl EventSink {
    fn cli(stream: bool) -> Self {
        Self::Cli {
            stream,
            gate: Arc::default(),
        }
    }

    fn gate(&self) -> &Arc<OutputGate> {
        match self {
            Self::Cli { gate, .. } | Self::Channel(_, gate) => gate,
        }
    }

    async fn emit(&self, event: Value) {
        match self {
            Self::Cli { stream: true, gate } => {
                if let Err(error) = crate::output::write_event(&event)
                    && crate::output::is_closed(&error)
                {
                    gate.close();
                }
            }
            Self::Cli { stream: false, .. } => {}
            Self::Channel(sender, _) => {
                let _ = sender.send(event).await;
            }
        }
    }
}

/// The parts of `ClientOptions` that shape `initialize` and what follows it.
struct Handshake {
    protocol_version: u16,
    client_capabilities: Option<Value>,
    advertise: Map<String, Value>,
    client_info: Option<(String, String)>,
    authenticate: Option<String>,
}

/// Native ACP client. Dropping it closes only its connection, not the remote session.
///
/// It wraps an [`rpc::Peer`] and registers the QueryMT inbound handler (event compaction,
/// assistant-text capture, cursor recording and the built-in permission and elicitation replies).
pub struct AcpClient {
    peer: Peer,
    initialized: Mutex<Option<(acp::InitializeResponse, Value)>>,
    handshake: Handshake,
    /// Set once the agent answered `_querymt/session/runtimeState` with `-32601` (D10).
    runtime_state_unsupported: std::sync::atomic::AtomicBool,
    /// Results of gate discovery calls (`ext` commands), by method, for this connection.
    gate_cache: Mutex<HashMap<String, Value>>,
    assistant_text: Arc<Mutex<AssistantText>>,
    cursors: AnnouncedCursors,
    event_sink: EventSink,
}

impl AcpClient {
    /// Connect using the CLI event sink. With stream_events=true, events go to stdout.
    pub async fn connect(
        url: &str,
        endpoint: &str,
        permission: PermissionPolicy,
        stream_events: bool,
    ) -> Result<Self> {
        let events = if stream_events {
            Events::Stdout
        } else {
            Events::Quiet
        };
        Self::connect_ws(
            url,
            endpoint,
            ClientOptions::default()
                .permission(permission)
                .events(events),
        )
        .await
    }

    /// Connect without writing events to stdout. The caller must drain the bounded receiver.
    /// Assistant text is capped at 1 MiB; finish capture to get the text and truncation flag.
    pub async fn connect_with_events(
        url: &str,
        endpoint: &str,
        permission: PermissionPolicy,
        event_tx: mpsc::Sender<Value>,
    ) -> Result<Self> {
        Self::connect_ws(
            url,
            endpoint,
            ClientOptions::default()
                .permission(permission)
                .events(Events::Channel(event_tx)),
        )
        .await
    }

    /// Open a WebSocket to `url` (`endpoint` is the label used in errors) and connect over it.
    pub async fn connect_ws(url: &str, endpoint: &str, options: ClientOptions) -> Result<Self> {
        let transport = websocket::connect(
            url,
            endpoint,
            &WebSocketOptions {
                connect_timeout: options.connect_timeout,
                headers: options.headers.clone(),
                extra_roots: options.extra_roots.clone(),
            },
        )
        .await?;
        Ok(Self::connect_with(transport, options))
    }

    /// Run a client over an already connected transport.
    pub fn connect_with(transport: Transport, options: ClientOptions) -> Self {
        let (event_sink, text_limit) = match options.events.clone() {
            Events::Quiet => (EventSink::cli(false), None),
            Events::Stdout => (EventSink::cli(true), None),
            Events::Channel(sender) => (
                EventSink::Channel(sender, Arc::default()),
                Some(CHANNEL_TEXT_LIMIT),
            ),
        };
        let assistant_text = Arc::new(Mutex::new(AssistantText {
            limit: text_limit,
            ..Default::default()
        }));
        let cursors: AnnouncedCursors = Arc::new(Mutex::new(HashMap::new()));
        let handler = QueryMtHandler {
            assistant_text: assistant_text.clone(),
            cursors: cursors.clone(),
            permission: options.permission,
            event_sink: event_sink.clone(),
            extension_events: options.extension_events,
            diagnostics: options.diagnostics,
        };
        let responders = options
            .responders
            .into_iter()
            .map(|inner| {
                Arc::new(EventingResponder {
                    inner,
                    sink: event_sink.clone(),
                }) as Arc<dyn Responder>
            })
            .collect();
        let peer = Peer::start(
            transport,
            Arc::new(handler),
            PeerConfig {
                request_timeout: options.request_timeout,
                diagnostics: options.diagnostics,
                trace: options.trace,
                responders,
                meta: options.meta,
            },
        );
        Self {
            peer,
            initialized: Mutex::new(None),
            handshake: Handshake {
                protocol_version: options.protocol_version,
                client_capabilities: options.client_capabilities,
                advertise: options.advertise,
                client_info: options.client_info,
                authenticate: options.authenticate,
            },
            runtime_state_unsupported: std::sync::atomic::AtomicBool::new(false),
            gate_cache: Mutex::new(HashMap::new()),
            assistant_text,
            cursors,
            event_sink,
        }
    }

    pub async fn emit(&self, event: Value) {
        self.event_sink.emit(event).await;
    }

    /// Resolves when a write of an event to stdout fails because the reader has gone.
    pub async fn wait_output_closed(&self) {
        self.event_sink.gate().wait_closed().await;
    }

    /// Whether a write of an event to stdout failed because the reader has gone.
    pub fn output_closed(&self) -> bool {
        self.event_sink.gate().is_closed()
    }

    pub async fn capture_assistant_text(&self, session_id: Option<&str>) {
        let mut buffer = self.assistant_text.lock().await;
        buffer.session_id = session_id.map(str::to_owned);
        buffer.text.clear();
        buffer.truncated = false;
    }

    /// End capture and take the text and its truncation flag atomically.
    pub async fn finish_assistant_text(&self) -> (String, bool) {
        let mut buffer = self.assistant_text.lock().await;
        buffer.session_id = None;
        (
            std::mem::take(&mut buffer.text),
            std::mem::take(&mut buffer.truncated),
        )
    }

    /// Whether this connection's agent has already answered the runtime-state method with
    /// `-32601`, so callers can skip asking again.
    pub fn runtime_state_unsupported(&self) -> bool {
        self.runtime_state_unsupported
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Remember that the agent does not implement the runtime-state method.
    pub fn set_runtime_state_unsupported(&self) {
        self.runtime_state_unsupported
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub async fn initialize(&self) -> Result<acp::InitializeResponse> {
        Ok(self.initialize_both().await?.0)
    }

    /// The `initialize` result exactly as the agent sent it (unknown fields and `_meta` kept).
    pub async fn initialize_raw(&self) -> Result<Value> {
        Ok(self.initialize_both().await?.1)
    }

    async fn initialize_both(&self) -> Result<(acp::InitializeResponse, Value)> {
        if let Some(cached) = self.initialized.lock().await.clone() {
            return Ok(cached);
        }
        let params = initialize_request_params(&self.handshake)?;
        let raw = self
            .request_raw("initialize", params, self.peer.request_timeout())
            .await?;
        // An agent may answer with another protocol version; that is not refused.
        let typed: acp::InitializeResponse =
            serde_json::from_value(raw.clone()).map_err(|error| {
                anyhow::Error::new(RpcError::Decode {
                    method: "initialize".into(),
                    source: error.to_string(),
                })
            })?;
        if let Some(method) = &self.handshake.authenticate {
            let advertised = typed
                .auth_methods
                .iter()
                .any(|known| known.id().to_string() == *method);
            if !advertised {
                return Err(anyhow::Error::new(crate::error::CliError::Usage(format!(
                    "the agent does not advertise the auth method `{method}`"
                ))));
            }
            self.request_raw(
                "authenticate",
                json!({"methodId": method}),
                self.peer.request_timeout(),
            )
            .await?;
        }
        *self.initialized.lock().await = Some((typed.clone(), raw.clone()));
        Ok((typed, raw))
    }

    /// Every inbound frame that has a `method`, in order and without loss. Subscribe before the
    /// first request to see early frames. The receiver ends when the connection does.
    pub fn subscribe(&self) -> mpsc::UnboundedReceiver<Arc<Value>> {
        self.peer.subscribe()
    }

    /// How the connection ended, once it has, and whether the peer closed it cleanly.
    pub fn connection_end(&self) -> Option<(RpcError, bool)> {
        self.peer.connection_end()
    }

    /// Wait until every frame queued so far (replies included) has been written.
    pub async fn flush(&self) -> Result<()> {
        self.peer.flush().await
    }

    /// Send one request with `method` exactly as given (no `_` prefix is added) and return its
    /// `result` unchanged. The connection is initialized first.
    pub async fn call_raw(&self, method: &str, params: Value) -> Result<Value> {
        self.initialize().await?;
        self.request_raw(method, params, self.peer.request_timeout())
            .await
    }

    /// Like [`call_raw`](Self::call_raw) with its own deadline.
    pub async fn call_raw_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        self.initialize().await?;
        self.request_raw(method, params, timeout).await
    }

    /// `call_raw(method, {})`, remembered for the rest of this connection: several gated
    /// commands in one batch cost one discovery request. Only successes are remembered.
    pub async fn call_raw_cached(&self, method: &str) -> Result<Value> {
        if let Some(known) = self.gate_cache.lock().await.get(method) {
            return Ok(known.clone());
        }
        let result = self.call_raw(method, json!({})).await?;
        self.gate_cache
            .lock()
            .await
            .insert(method.to_owned(), result.clone());
        Ok(result)
    }

    /// The per-request wait this client was configured with.
    pub fn request_timeout(&self) -> Duration {
        self.peer.request_timeout()
    }

    /// Send one notification with `method` exactly as given and wait until it is flushed.
    pub async fn notify_raw(&self, method: &str, params: Value) -> Result<()> {
        self.initialize().await?;
        self.peer.notify(method, params).await
    }

    pub async fn extension(&self, method: &str, params: Value) -> Result<Value> {
        let wire = if method.starts_with('_') {
            method.to_string()
        } else {
            format!("_{method}")
        };
        self.request(UntypedMessage::new(&wire, params)?).await
    }

    pub async fn new_session(
        &self,
        cwd: impl Into<std::path::PathBuf>,
        profile: Option<&str>,
    ) -> Result<(acp::NewSessionResponse, Value)> {
        let mut request = acp::NewSessionRequest::new(cwd.into());
        if let Some(profile_id) = profile {
            request = request.meta(crate::session::profile_meta(profile_id));
        }
        self.request_json(request).await
    }

    pub async fn list_sessions(
        &self,
        cwd: Option<std::path::PathBuf>,
        cursor: Option<String>,
        session_filters: Option<Map<String, Value>>,
    ) -> Result<acp::ListSessionsResponse> {
        self.request(build_list_sessions_request(cwd, cursor, session_filters))
            .await
    }

    pub async fn load_session(
        &self,
        session_id: String,
        cwd: std::path::PathBuf,
    ) -> Result<(acp::LoadSessionResponse, Value)> {
        self.request_json(acp::LoadSessionRequest::new(session_id, cwd))
            .await
    }

    pub async fn resume_session(
        &self,
        session_id: String,
        cwd: std::path::PathBuf,
    ) -> Result<(acp::ResumeSessionResponse, Value)> {
        self.request_json(acp::ResumeSessionRequest::new(session_id, cwd))
            .await
    }

    /// The cursors the agent announced for `session_id` on this connection
    /// (live or replayed by a load), in the order they arrived.
    pub async fn announced_cursors(&self, session_id: &str) -> Vec<Value> {
        self.cursors
            .lock()
            .await
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Fork `session_id`, at `cursor_id` when given (the whole session
    /// otherwise).
    pub async fn fork_session(
        &self,
        session_id: String,
        cwd: std::path::PathBuf,
        cursor_id: Option<String>,
    ) -> Result<acp::ForkSessionResponse> {
        let mut request = acp::ForkSessionRequest::new(session_id, cwd);
        if let Some(cursor_id) = cursor_id {
            request = request.cursor_id(acp::CursorId::new(cursor_id));
        }
        self.request(request).await
    }

    pub async fn close_session(&self, session_id: String) -> Result<acp::CloseSessionResponse> {
        self.request(acp::CloseSessionRequest::new(session_id))
            .await
    }

    pub async fn set_mode(
        &self,
        session_id: String,
        mode: String,
    ) -> Result<acp::SetSessionModeResponse> {
        self.request(acp::SetSessionModeRequest::new(session_id, mode))
            .await
    }

    pub async fn set_model_entry(
        &self,
        session_id: &str,
        value: &str,
        model_entry: Value,
    ) -> Result<(acp::SetSessionConfigOptionResponse, Value)> {
        self.request_json(
            acp::SetSessionConfigOptionRequest::new(session_id.to_owned(), "model", value).meta(
                Map::from_iter([("querymt".into(), json!({"modelEntry": model_entry}))]),
            ),
        )
        .await
    }

    pub async fn set_config(
        &self,
        session_id: String,
        config_id: &str,
        value: &str,
    ) -> Result<(acp::SetSessionConfigOptionResponse, Value)> {
        self.request_json(acp::SetSessionConfigOptionRequest::new(
            session_id,
            config_id.to_string(),
            value,
        ))
        .await
    }

    pub async fn prompt(
        &self,
        session_id: String,
        text: String,
        timeout: Option<Duration>,
    ) -> Result<acp::PromptResponse> {
        let request = self.request_with_timeout(
            acp::PromptRequest::new(
                session_id,
                vec![acp::ContentBlock::Text(acp::TextContent::new(text))],
            ),
            timeout.unwrap_or(DEFAULT_PROMPT_TIMEOUT),
        );
        // A closed stdout stops the wait; the remote turn is not cancelled.
        tokio::select! {
            result = request => result,
            () = self.event_sink.gate().wait_closed() => {
                Err(anyhow::Error::new(crate::output::OutputError::Closed))
            }
        }
    }

    pub async fn cancel(&self, session_id: String) -> Result<()> {
        self.notify(acp::CancelNotification::new(session_id)).await
    }

    async fn request<R>(&self, request: R) -> Result<R::Response>
    where
        R: JsonRpcRequest + Send + Sync + 'static,
        R::Response: Send + 'static,
    {
        Ok(self
            .request_with_json(request, self.peer.request_timeout())
            .await?
            .0)
    }

    pub async fn request_json<R>(&self, request: R) -> Result<(R::Response, Value)>
    where
        R: JsonRpcRequest + Send + Sync + 'static,
        R::Response: Send + 'static,
    {
        self.request_with_json(request, self.peer.request_timeout())
            .await
    }

    async fn request_with_timeout<R>(&self, request: R, timeout: Duration) -> Result<R::Response>
    where
        R: JsonRpcRequest + Send + Sync + 'static,
        R::Response: Send + 'static,
    {
        Ok(self.request_with_json(request, timeout).await?.0)
    }

    async fn request_with_json<R>(
        &self,
        request: R,
        timeout: Duration,
    ) -> Result<(R::Response, Value)>
    where
        R: JsonRpcRequest + Send + Sync + 'static,
        R::Response: Send + 'static,
    {
        let message = request.to_untyped_message()?;
        let method = message.method.clone();
        let result = self.request_raw(&method, message.params, timeout).await?;
        let typed = R::Response::from_json(&method, result.clone()).map_err(|error| {
            anyhow::Error::new(RpcError::Decode {
                method: method.clone(),
                source: error.to_string(),
            })
        })?;
        Ok((typed, result))
    }

    async fn notify<N>(&self, notification: N) -> Result<()>
    where
        N: JsonRpcNotification + Send + Sync + 'static,
    {
        let message = notification.to_untyped_message()?;
        self.peer.notify(&message.method, message.params).await
    }

    async fn request_raw(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        self.peer.call(method, params, timeout).await
    }
}

fn build_list_sessions_request(
    cwd: Option<std::path::PathBuf>,
    cursor: Option<String>,
    session_filters: Option<Map<String, Value>>,
) -> acp::ListSessionsRequest {
    let mut request = acp::ListSessionsRequest::new();
    if let Some(cwd) = cwd {
        request = request.cwd(cwd);
    }
    if let Some(cursor) = cursor {
        request = request.cursor(cursor);
    }
    if let Some(meta) = session_filters {
        request = request.meta(meta);
    }
    request
}

/// The QueryMT inbound handler: compacts `session/update` and the QueryMT notifications into
/// events, records assistant text and cursors, and answers every inbound request.
struct QueryMtHandler {
    assistant_text: Arc<Mutex<AssistantText>>,
    cursors: AnnouncedCursors,
    permission: PermissionPolicy,
    event_sink: EventSink,
    /// Also emit every `_`-prefixed notification as `{"type":"extension"}`.
    extension_events: bool,
    diagnostics: Diagnostics,
}

/// Emits the event of a responder's answer on the client's event sink.
struct EventingResponder {
    inner: Arc<dyn Responder>,
    sink: EventSink,
}

impl Responder for EventingResponder {
    fn matches(&self, method: &str) -> bool {
        self.inner.matches(method)
    }

    fn answer<'a>(&'a self, frame: &'a Value) -> BoxFuture<'a, Answered> {
        Box::pin(async move {
            let mut answered = self.inner.answer(frame).await;
            if let Some(event) = answered.event.take() {
                self.sink.emit(event).await;
            }
            answered
        })
    }
}

impl InboundHandler for QueryMtHandler {
    fn handle<'a>(&'a self, value: &'a Value, out: &'a Outgoing) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let method = value
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let params = value.get("params").cloned().unwrap_or(Value::Null);
            let event_sink = &self.event_sink;
            if self.extension_events && value.get("id").is_none() && method.starts_with('_') {
                event_sink
                    .emit(json!({"type": "extension", "method": method, "params": params}))
                    .await;
            }
            if method == "session/update" {
                let session_id = params.get("sessionId").cloned().unwrap_or(Value::Null);
                let update = params.get("update").cloned().unwrap_or(Value::Null);
                if let Some(event) = events::compact_session_update(&session_id, &update) {
                    if params["_meta"]["querymtReplay"] != true {
                        self.assistant_text.lock().await.observe(&event);
                    }
                    if event["type"] == "cursor" {
                        record_cursor(&self.cursors, &event).await;
                    }
                    event_sink.emit(event).await;
                }
            } else if matches!(
                method.as_str(),
                "querymt/session/inputState" | "_querymt/session/inputState"
            ) && let Some(event) = events::compact_input_state(&params)
            {
                event_sink.emit(event).await;
            }

            if value.get("id").is_none()
                && matches!(
                    method.as_str(),
                    "querymt/mesh/peerAccessChanged" | "_querymt/mesh/peerAccessChanged"
                )
                && params["version"].as_u64() == Some(1)
                && let (
                    Some(peer_id),
                    Some(direction @ ("incoming" | "outgoing")),
                    Some(reason @ ("policy" | "quota" | "availability" | "catalog")),
                ) = (
                    params["peer_id"].as_str(),
                    params["direction"].as_str(),
                    params["reason"].as_str(),
                )
            {
                event_sink.emit(json!({"type": "mesh_peer_access_changed", "version": 1, "peer_id": peer_id, "direction": direction, "reason": reason})).await;
            }

            if let Some(id) = value.get("id").cloned() {
                let (reply, event) = inbound_request_reply(id, &method, &params, self.permission);
                if reply["error"]["code"] == -32601 {
                    self.diagnostics
                        .report(&format!("unhandled request {method}: answered -32601"));
                }
                // A failing reply must not stop the handling of later frames: report it and go on.
                if !out.send(&reply) {
                    self.diagnostics.report(&format!(
                        "inbound error: cannot reply to {method}: writer is closed"
                    ));
                }
                if let Some(event) = event {
                    event_sink.emit(event).await;
                }
            }
        })
    }
}

/// The reply to one inbound request, and the event it produces. Every request gets a reply:
/// params that do not parse are answered with `-32602`.
pub fn inbound_request_reply(
    id: Value,
    method: &str,
    params: &Value,
    permission: PermissionPolicy,
) -> (Value, Option<Value>) {
    if acp::RequestPermissionRequest::matches_method(method) {
        let request = match acp::RequestPermissionRequest::parse_message(method, params) {
            Ok(request) => request,
            Err(error) => {
                return (
                    error_reply(id, -32602, format!("invalid params: {error}")),
                    None,
                );
            }
        };
        let (response, event) = policy::permission_response(&request, permission);
        return match response.into_json(method) {
            Ok(result) => (
                json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                Some(event),
            ),
            Err(error) => (
                error_reply(id, -32603, format!("internal error: {error}")),
                None,
            ),
        };
    }
    if acp::CreateElicitationRequest::matches_method(method) {
        let request = match acp::CreateElicitationRequest::parse_message(method, params) {
            Ok(request) => request,
            Err(error) => {
                return (
                    error_reply(id, -32602, format!("invalid params: {error}")),
                    None,
                );
            }
        };
        return match policy::elicitation_cancel_response().into_json(method) {
            Ok(result) => {
                let event = policy::elicitation_event(&id, &request);
                (
                    json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    Some(event),
                )
            }
            Err(error) => (
                error_reply(id, -32603, format!("internal error: {error}")),
                None,
            ),
        };
    }

    (
        error_reply(id, -32601, format!("qmacp does not support {method}")),
        None,
    )
}

/// Apply the handshake overrides to the default `initialize` params.
fn initialize_params(handshake: &Handshake, mut params: Value) -> Value {
    params["protocolVersion"] = json!(handshake.protocol_version);
    if let Some(capabilities) = &handshake.client_capabilities {
        params["clientCapabilities"] = capabilities.clone();
    }
    if !handshake.advertise.is_empty() {
        let capabilities = &mut params["clientCapabilities"];
        if !capabilities["_meta"].is_object() {
            capabilities["_meta"] = json!({});
        }
        for (key, value) in &handshake.advertise {
            capabilities["_meta"][key] = value.clone();
        }
    }
    if let Some((name, version)) = &handshake.client_info {
        params["clientInfo"]["name"] = json!(name);
        params["clientInfo"]["version"] = json!(version);
    }
    params
}

/// The handshake requests `pipe --init` sends, in order: `initialize` built from the options
/// with the same builder as [`AcpClient::initialize`], then `authenticate` when one is set. Each is
/// `(method, params)`, without the outbound `_meta` merge.
pub fn handshake_requests(options: &ClientOptions) -> Result<Vec<(String, Value)>> {
    let handshake = Handshake {
        protocol_version: options.protocol_version,
        client_capabilities: options.client_capabilities.clone(),
        advertise: options.advertise.clone(),
        client_info: options.client_info.clone(),
        authenticate: options.authenticate.clone(),
    };
    let mut requests = vec![(
        "initialize".to_owned(),
        initialize_request_params(&handshake)?,
    )];
    if let Some(method) = &handshake.authenticate {
        requests.push(("authenticate".to_owned(), json!({ "methodId": method })));
    }
    Ok(requests)
}

/// The `initialize` params qmacp sends: the default request with the handshake options applied.
fn initialize_request_params(handshake: &Handshake) -> Result<Value> {
    let request = acp::InitializeRequest::new(ProtocolVersion::V1)
        .client_capabilities(client_capabilities())
        .client_info(acp::Implementation::new("qmacp", env!("CARGO_PKG_VERSION")));
    Ok(initialize_params(handshake, serde_json::to_value(request)?))
}

fn client_capabilities() -> acp::ClientCapabilities {
    acp::ClientCapabilities::new()
        .terminal(false)
        .elicitation(
            acp::ElicitationCapabilities::new().form(acp::ElicitationFormCapabilities::new()),
        )
        // Delegated child sessions arrive as `subagent_update`s, and positions
        // in a session's timeline as `cursor_update`s (usable by `fork`).
        .subagents(acp::SubagentCapabilities::new())
        .session(
            acp::ClientSessionCapabilities::new().cursors(acp::SessionCursorsCapabilities::new()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_advertises_subagents_and_cursors() {
        let request = acp::InitializeRequest::new(ProtocolVersion::V1)
            .client_capabilities(client_capabilities());
        let wire = serde_json::to_value(&request).unwrap();
        let capabilities = &wire["clientCapabilities"];
        assert!(capabilities["subagents"].is_object(), "{capabilities}");
        assert!(
            capabilities["session"]["cursors"].is_object(),
            "{capabilities}"
        );
        // What it advertised before is still advertised.
        assert_eq!(capabilities["terminal"], false);
        assert!(capabilities["elicitation"]["form"].is_object());
    }

    /// A transport whose write never completes, as a writer stalled in `send()`.
    struct StalledSink(Arc<std::sync::Mutex<Vec<Value>>>);

    impl crate::transport::FrameSink for StalledSink {
        fn send(&mut self, text: String) -> BoxFuture<'_, Result<(), String>> {
            self.0
                .lock()
                .unwrap()
                .push(serde_json::from_str(&text).unwrap());
            Box::pin(std::future::pending())
        }
    }

    struct SilentStream;

    impl crate::transport::FrameStream for SilentStream {
        fn next(
            &mut self,
        ) -> BoxFuture<'_, Result<Option<crate::transport::Inbound>, crate::rpc::RpcError>>
        {
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_write_deadline_is_classified_as_timeout() {
        use crate::error::{CliError, ExitCode};

        let written = Arc::new(std::sync::Mutex::new(Vec::new()));
        let transport = crate::transport::Transport {
            name: "WebSocket",
            sink: Box::new(StalledSink(written.clone())),
            stream: Box::new(SilentStream),
        };
        let client = AcpClient::connect_with(transport, ClientOptions::default());
        let started = tokio::time::Instant::now();
        let error = client.cancel("fixture-session".into()).await.unwrap_err();
        assert_eq!(started.elapsed(), crate::rpc::DEFAULT_REQUEST_TIMEOUT);
        assert_eq!(written.lock().unwrap()[0]["method"], "session/cancel");
        assert!(error.is::<tokio::time::error::Elapsed>());
        let error = CliError::from_notification(error);
        assert_eq!(error.exit_code(), ExitCode::Timeout);
        assert_eq!(error.exit_code().as_i32(), 4);
        assert!(
            error
                .to_string()
                .contains("WebSocket notification write timed out")
        );
    }

    #[tokio::test]
    async fn secure_websocket_starts_a_tls_handshake_without_panicking() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("wss://{}/acp/ws", listener.local_addr().unwrap());
        let peer = tokio::spawn(async move {
            let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .expect("TLS fixture did not receive a connection")
                .unwrap();
            let mut first_byte = [0];
            tokio::time::timeout(Duration::from_secs(2), socket.read_exact(&mut first_byte))
                .await
                .unwrap()
                .unwrap();
            first_byte[0]
        });
        let (tx, _rx) = mpsc::channel(1);
        let result =
            AcpClient::connect_with_events(&url, "fixture", PermissionPolicy::Cancel, tx).await;
        assert!(result.is_err(), "the fixture closes before completing TLS");
        assert_eq!(
            peer.await.unwrap(),
            22,
            "the first TLS record must be a handshake"
        );
    }

    #[test]
    fn bounded_assistant_text_preserves_a_utf8_prefix_and_reports_truncation() {
        let mut buffer = AssistantText {
            session_id: Some("wanted".into()),
            limit: Some(5),
            ..Default::default()
        };
        buffer.observe(&json!({"type": "text", "role": "assistant", "sessionId": "other", "text": "not this session"}));
        buffer.observe(&json!({"type": "text", "role": "assistant", "sessionId": "wanted", "text": "\u{e9}\u{e9}\u{e9}"}));
        assert_eq!(buffer.text, "\u{e9}\u{e9}");
        assert!(buffer.truncated);
        buffer.observe(
            &json!({"type": "text", "role": "assistant", "sessionId": "wanted", "text": "later"}),
        );
        assert_eq!(buffer.text, "\u{e9}\u{e9}");
    }

    #[test]
    fn list_sessions_request_repeats_filters_on_each_cursor_and_omits_empty_metadata() {
        let filters = serde_json::from_value::<Map<String, Value>>(json!({
            "querymt": {
                "sessionFilters": {
                    "resolution": "open",
                    "archive": "excluded",
                    "pinned": false
                }
            }
        }))
        .unwrap();

        for cursor in [None, Some("next-page".to_string())] {
            let request = build_list_sessions_request(None, cursor.clone(), Some(filters.clone()));
            let params = request.to_untyped_message().unwrap().params;
            assert_eq!(
                params["_meta"]["querymt"]["sessionFilters"]["resolution"],
                "open"
            );
            assert_eq!(
                params["_meta"]["querymt"]["sessionFilters"]["archive"],
                "excluded"
            );
            assert_eq!(
                params["_meta"]["querymt"]["sessionFilters"]["pinned"],
                false
            );
            assert_eq!(
                params.get("cursor").and_then(Value::as_str),
                cursor.as_deref()
            );
        }

        let request = build_list_sessions_request(None, None, None);
        let params = request.to_untyped_message().unwrap().params;
        assert!(params.get("_meta").is_none());
    }

    #[test]
    fn permission_reply_uses_allow_once_by_default() {
        let request = acp::RequestPermissionRequest::new(
            "session-1",
            acp::ToolCallUpdate::new("tool-1", acp::ToolCallUpdateFields::new()),
            vec![
                acp::PermissionOption::new(
                    "reject",
                    "Reject",
                    acp::PermissionOptionKind::RejectOnce,
                ),
                acp::PermissionOption::new("allow", "Allow", acp::PermissionOptionKind::AllowOnce),
            ],
        );
        let params = request.to_untyped_message().unwrap().params;
        let (reply, event) = inbound_request_reply(
            json!("querymt:conn:1"),
            "session/request_permission",
            &params,
            PermissionPolicy::AllowOnce,
        );
        assert_eq!(reply["id"], "querymt:conn:1");
        assert_eq!(reply["result"]["outcome"]["optionId"], "allow");
        assert_eq!(event.unwrap()["optionId"], "allow");
    }

    #[test]
    fn elicitation_reply_cancels_and_keeps_string_id() {
        let request = acp::CreateElicitationRequest::new(
            acp::ElicitationFormMode::new(
                acp::ElicitationSessionScope::new("session-1"),
                acp::ElicitationSchema::new().string("selection", true),
            ),
            "choose",
        );
        let params = request.to_untyped_message().unwrap().params;
        let (reply, event) = inbound_request_reply(
            json!("elic-1"),
            "elicitation/create",
            &params,
            PermissionPolicy::AllowOnce,
        );
        assert_eq!(reply["id"], "elic-1");
        assert_eq!(reply["result"]["action"], "cancel");
        assert_eq!(event.unwrap()["cancelled"], true);
    }
}
