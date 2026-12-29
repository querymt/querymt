use crate::mcp::progress::{CURRENT_PROGRESS, McpNotificationRouter, ProgressSink, ProgressUpdate};
use crate::{
    chat::{FunctionTool, MediaKind, MediaPart, MediaSource, MediaType, Tool, ToolResultPart},
    tool_decorator::CallFunctionTool,
};
use anyhow::Result;
use async_trait::async_trait;
use base64::Engine;
use jsonschema::ValidationError;
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResult, CancelTaskParams,
    CancelledNotification, CancelledNotificationParam, ClientRequest, ContentBlock,
    CreateTaskResult, GetTaskParams, RequestId, ResourceContents, ServerResult, TaskPayload,
    Tool as RmcpTool,
};
use rmcp::service::{PeerRequestOptions, ServerSink, ServiceError};
use serde_json::Value;
use std::convert::TryFrom;
use std::{sync::Arc, time::Duration};
#[cfg(feature = "tracing")]
use tracing::instrument;

/// Error type for when the schema in the RMCP Tool doesn't match your ParametersSchema.
#[derive(thiserror::Error, Debug)]
pub enum AdapterError {
    #[error("failed to serialize RMCP schema to JSON for tool `{tool_name}`: {source}")]
    SerdeJson {
        tool_name: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("failed to validate RMCP schema for tool `{tool_name}`: {source}")]
    ValidationError {
        tool_name: String,
        #[source] // Keep the original error!
        source: jsonschema::ValidationError<'static>,
    },
}

impl TryFrom<RmcpTool> for FunctionTool {
    type Error = AdapterError;

    #[cfg_attr(feature = "tracing", instrument(name = "from_mcp_tool", skip(r)))]
    fn try_from(r: RmcpTool) -> Result<Self, Self::Error> {
        let tool_name = r.name.to_string();
        log::debug!("adding mcp tool: {}", tool_name);

        let schema = r.schema_as_json_value();
        jsonschema::draft202012::meta::validate(&schema).map_err(|err| {
            // Because lifetimes can be tricky, we take ownership of the error
            let static_err: ValidationError<'static> = err.to_owned();
            AdapterError::ValidationError {
                tool_name: tool_name.clone(), // We need the tool_name here
                source: static_err,
            }
        })?;

        let mut description = r.description.clone().unwrap_or_default().to_string();
        if let Some(output_schema) = r.output_schema
            && let Ok(os_str) = serde_json::to_string(&output_schema)
        {
            description = format!("{}. Returns {}", description, os_str);
        }

        Ok(FunctionTool {
            name: tool_name,
            description,
            parameters: schema,
            strict: None,
        })
    }
}

impl TryFrom<RmcpTool> for Tool {
    type Error = AdapterError;

    fn try_from(r: RmcpTool) -> Result<Self, Self::Error> {
        let func = FunctionTool::try_from(r)?;
        Ok(Tool {
            tool_type: "function".to_string(), // or whatever you want here
            function: func,
        })
    }
}

/// Failure of an MCP tool call, kept typed so callers can tell an in-band
/// tool error from a transport failure.
///
/// Travels inside the `anyhow::Error` returned by
/// [`CallFunctionTool::call`]; recover it with `downcast_ref`.
#[derive(thiserror::Error, Debug)]
pub enum McpToolError {
    /// The server returned a result with `isError: true`. `parts` is the
    /// server's content, mapped exactly like a successful result.
    #[error("{}", reported_message(.parts))]
    Reported { parts: Vec<ToolResultPart> },
    /// The server asked for additional client input (MRTR), which is unsupported.
    #[error("MCP server requested additional input, which is not supported")]
    InputRequiredUnsupported,
    /// A server-side task ended `failed` or `cancelled`, or needed input.
    #[error("MCP task {status}: {message}")]
    TaskFailed { status: String, message: String },
    /// Transport or protocol failure.
    #[error(transparent)]
    Service(#[from] ServiceError),
}

/// Concatenated text parts, or a generic message when there are none.
fn reported_message(parts: &[ToolResultPart]) -> String {
    let text: String = parts
        .iter()
        .filter_map(|p| match p {
            ToolResultPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    if text.is_empty() {
        "MCP tool reported an error".to_owned()
    } else {
        text
    }
}

/// Map a final `CallToolResult` to tool-result parts.
///
/// When `content` is empty and `structuredContent` is a non-null value, the
/// latter is returned as JSON text; it is never added next to existing
/// content. rmcp keeps an explicit `null` as `Some(Null)`, which is treated
/// as absent. `isError: true` yields [`McpToolError::Reported`].
fn map_call_result(result: CallToolResult) -> Result<Vec<ToolResultPart>, McpToolError> {
    let CallToolResult {
        content,
        structured_content,
        is_error,
        ..
    } = result;
    let parts = with_structured_fallback(
        content
            .into_iter()
            .map(ToolResultPart::from_mcp_content)
            .collect(),
        structured_content.as_ref(),
    );
    if is_error == Some(true) {
        Err(McpToolError::Reported { parts })
    } else {
        Ok(parts)
    }
}

fn with_structured_fallback(
    mut parts: Vec<ToolResultPart>,
    structured: Option<&Value>,
) -> Vec<ToolResultPart> {
    if parts.is_empty()
        && let Some(value) = structured.filter(|v| !v.is_null())
    {
        parts.push(ToolResultPart::Text {
            text: value.to_string(),
        });
    }
    parts
}

/// Conversion failures for a native MCP `tools/call` result, not transport errors.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum NativeToolResultError {
    /// A valid tool result with `isError: true`; deliver its parts as a failed tool outcome.
    #[error("MCP tool reported an error")]
    Reported { parts: Vec<ToolResultPart> },
    #[error("MCP server requested additional input, which is not supported")]
    InputRequiredUnsupported,
    #[error("Invalid MCP tool result")]
    InvalidResult,
    #[error("Invalid media in MCP tool result")]
    InvalidMedia,
    #[error("MCP tool structured output does not match the declared schema")]
    InvalidStructuredContent,
}

/// Convert the inner `tools/call` result after transport decoding and size checks.
/// Pass the bound tool's already-compiled, offline output validator, if declared.
/// Transport metadata is ignored, and validation errors do not retain raw input.
pub fn map_native_call_result(
    result: Value,
    output_schema: Option<&jsonschema::Validator>,
) -> Result<Vec<ToolResultPart>, NativeToolResultError> {
    use NativeToolResultError as Error;

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CompleteResult {
        #[serde(default)]
        content: Vec<Value>,
        structured_content: Option<Value>,
        #[serde(default)]
        is_error: bool,
    }

    let fields = result.as_object().ok_or(Error::InvalidResult)?;
    match fields.get("resultType") {
        None => {}
        Some(Value::String(kind)) if kind == "complete" => {}
        Some(Value::String(kind)) if kind == "input_required" => {
            return Err(Error::InputRequiredUnsupported);
        }
        _ => return Err(Error::InvalidResult),
    }
    if !["content", "structuredContent", "isError"]
        .iter()
        .any(|field| fields.contains_key(*field))
    {
        return Err(Error::InvalidResult);
    }
    let structured_present = fields.contains_key("structuredContent");
    let CompleteResult {
        content,
        structured_content,
        is_error,
    } = serde_json::from_value(result).map_err(|_| Error::InvalidResult)?;
    let structured = structured_content
        .as_ref()
        .or(structured_present.then_some(&Value::Null));
    if !is_error
        && let Some(schema) = output_schema
        && !structured.is_some_and(|value| schema.is_valid(value))
    {
        return Err(Error::InvalidStructuredContent);
    }

    let parts = content
        .into_iter()
        .map(map_native_block)
        .collect::<Result<Vec<_>, _>>()?;
    let parts = with_structured_fallback(parts, structured);
    if is_error {
        Err(Error::Reported { parts })
    } else {
        Ok(parts)
    }
}

fn map_native_block(block: Value) -> Result<ToolResultPart, NativeToolResultError> {
    use NativeToolResultError as Error;

    match block.get("type").and_then(Value::as_str) {
        Some("resource")
            if block["resource"].get("text").is_some()
                && block["resource"].get("blob").is_some() =>
        {
            // Do not let the untagged text variant swallow a binary payload.
            Err(Error::InvalidResult)
        }
        Some("text" | "image" | "audio" | "resource_link" | "resource") => {
            let block = serde_json::from_value(block).map_err(|_| Error::InvalidResult)?;
            map_content_block(block, ContentMode::Native)
        }
        // rmcp rejects unknown discriminators before its typed fallback can run.
        Some(kind) if !kind.is_empty() => Ok(native_json_content(block)),
        _ => Err(Error::InvalidResult),
    }
}

fn native_json_content(mut block: Value) -> ToolResultPart {
    strip_content_metadata(&mut block);
    ToolResultPart::Text {
        text: block.to_string(),
    }
}

fn strip_content_metadata(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.remove("_meta");
            fields.values_mut().for_each(strip_content_metadata);
        }
        Value::Array(values) => values.iter_mut().for_each(strip_content_metadata),
        _ => {}
    }
}

/// Poll interval when the server suggests none.
const DEFAULT_TASK_POLL: Duration = Duration::from_secs(1);
/// Upper bound on any server-suggested poll interval.
const MAX_TASK_POLL: Duration = Duration::from_secs(10);

pub struct McpToolAdapter {
    mcp_tool: RmcpTool,
    server: ServerSink,
    server_name: String,
    tool: Tool,
    router: Option<McpNotificationRouter>,
}

impl McpToolAdapter {
    pub fn try_new(
        mcp_tool: RmcpTool,
        server: ServerSink,
        server_name: String,
    ) -> Result<Self, Box<AdapterError>> {
        let tool = Tool::try_from(mcp_tool.clone())?;
        Ok(Self {
            mcp_tool,
            server,
            server_name,
            tool,
            router: None,
        })
    }

    /// Attach the router fed by this connection's client handler.
    ///
    /// Progress and task-status wake-ups only work with a router, because only
    /// the owner of the connection's `ClientHandler` can forward the server's
    /// notifications. Without one, calls send no progress token and tasks are
    /// polled on their interval alone.
    #[must_use]
    pub fn with_router(mut self, router: McpNotificationRouter) -> Self {
        self.router = Some(router);
        self
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    /// Whether the server declares this tool read-only (`readOnlyHint: true`).
    /// A missing or false hint counts as mutating.
    pub fn is_read_only(&self) -> bool {
        declares_read_only(&self.mcp_tool)
    }
}

/// `annotations.readOnlyHint == Some(true)`.
fn declares_read_only(tool: &RmcpTool) -> bool {
    tool.annotations
        .as_ref()
        .and_then(|a| a.read_only_hint)
        .unwrap_or(false)
}

/// Convert an MCP `ContentBlock` value into a canonical bounded tool-result part.
///
/// The conversion preserves each block's order and metadata. Media blocks use
/// the validated attachment model, so malformed MIME declarations fail
/// explicitly instead of being silently dropped. An unparseable blob MIME
/// falls back to an opaque attachment rather than fabricating a concrete type.
impl ToolResultPart {
    pub fn from_mcp_content(block: ContentBlock) -> Self {
        map_content_block(block, ContentMode::Peer).expect("peer content conversion is infallible")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContentMode {
    Peer,
    Native,
}

fn map_content_block(
    block: ContentBlock,
    mode: ContentMode,
) -> Result<ToolResultPart, NativeToolResultError> {
    let part = match block {
        ContentBlock::Text(t) => ToolResultPart::Text { text: t.text },
        ContentBlock::Image(img) => {
            inline_attachment(MediaKind::Image, Some(img.mime_type), &img.data, mode)?
        }
        ContentBlock::Audio(a) => {
            inline_attachment(MediaKind::Audio, Some(a.mime_type), &a.data, mode)?
        }
        ContentBlock::Resource(r) => match r.resource {
            ResourceContents::TextResourceContents {
                text, mime_type, ..
            } => {
                parse_mcp_mime(mime_type.as_deref(), mode)?;
                ToolResultPart::Text { text }
            }
            ResourceContents::BlobResourceContents {
                blob, mime_type, ..
            } => inline_attachment(MediaKind::Document, mime_type, &blob, mode)?,
            // The typed union is non-exhaustive.
            other => fallback_content(&other, mode)?,
        },
        ContentBlock::ResourceLink(r) => {
            let media_type = parse_mcp_mime(r.mime_type.as_deref(), mode)?;
            // Legacy peers can still classify a wildcard even though it cannot
            // appear as a canonical attachment MIME type.
            let kind = r
                .mime_type
                .as_deref()
                .and_then(media_kind_for_mime)
                .unwrap_or(MediaKind::Other);
            let mut media =
                mcp_media_part(kind, media_type, MediaSource::Url { url: r.uri }, mode)?;
            media.filename = Some(r.name);
            media.detail = r.description;
            ToolResultPart::Attachment(Box::new(media))
        }
        other => fallback_content(&other, mode)?,
    };
    Ok(part)
}

fn media_kind_for_mime(mime: &str) -> Option<MediaKind> {
    let parsed: mime::Mime = mime.parse().ok()?;
    Some(match parsed.type_().as_str() {
        "image" => MediaKind::Image,
        "audio" => MediaKind::Audio,
        "video" => MediaKind::Video,
        _ => return None,
    })
}

fn fallback_content(
    value: &impl serde::Serialize,
    mode: ContentMode,
) -> Result<ToolResultPart, NativeToolResultError> {
    if mode == ContentMode::Native {
        let value =
            serde_json::to_value(value).map_err(|_| NativeToolResultError::InvalidResult)?;
        Ok(native_json_content(value))
    } else {
        Ok(ToolResultPart::Text {
            text: serde_json::to_string(value).unwrap_or_default(),
        })
    }
}

fn parse_mcp_mime(
    mime: Option<&str>,
    mode: ContentMode,
) -> Result<Option<MediaType>, NativeToolResultError> {
    match mime.map(str::parse).transpose() {
        Ok(media_type) => Ok(media_type),
        Err(_) if mode == ContentMode::Peer => Ok(None),
        Err(_) => Err(NativeToolResultError::InvalidMedia),
    }
}

fn inline_attachment(
    kind: MediaKind,
    mime: Option<String>,
    encoded: &str,
    mode: ContentMode,
) -> Result<ToolResultPart, NativeToolResultError> {
    use NativeToolResultError::InvalidMedia;

    let mut media_type = parse_mcp_mime(mime.as_deref(), mode)?;
    let decoded = base64::engine::general_purpose::STANDARD.decode(encoded);
    let data = if mode == ContentMode::Native {
        let data = decoded.map_err(|_| InvalidMedia)?;
        if let Some(expected) = match kind {
            MediaKind::Image => Some("image"),
            MediaKind::Audio => Some("audio"),
            _ => None,
        } {
            if data.is_empty() || media_type.as_ref().map(MediaType::type_) != Some(expected) {
                return Err(InvalidMedia);
            }
        } else if media_type.is_none() {
            // Blob resources may omit MIME; keep the bytes as a generic attachment.
            media_type = Some(
                "application/octet-stream"
                    .parse()
                    .expect("valid MIME constant"),
            );
        }
        data
    } else {
        decoded.unwrap_or_default()
    };
    let media = mcp_media_part(kind, media_type, MediaSource::Inline { data }, mode)?;
    Ok(ToolResultPart::Attachment(Box::new(media)))
}

fn mcp_media_part(
    kind: MediaKind,
    media_type: Option<MediaType>,
    source: MediaSource,
    mode: ContentMode,
) -> Result<MediaPart, NativeToolResultError> {
    match MediaPart::new(kind, media_type, source) {
        Ok(media) => Ok(media),
        Err(_) if mode == ContentMode::Peer => Ok(MediaPart::new(
            MediaKind::Other,
            None,
            MediaSource::Url { url: String::new() },
        )
        .expect("opaque attachment without media type is always valid")),
        Err(_) => Err(NativeToolResultError::InvalidMedia),
    }
}

#[async_trait]
impl CallFunctionTool for McpToolAdapter {
    fn descriptor(&self) -> Tool {
        self.tool.clone()
    }

    fn server_name(&self) -> Option<&str> {
        Some(&self.server_name)
    }

    /// Calls the tool on the MCP server.
    ///
    /// An in-band `isError: true` result is returned as
    /// `Err(`[`McpToolError::Reported`]`)`.
    ///
    /// When the adapter has a router and the calling task has a
    /// [`ProgressSink`] in [`CURRENT_PROGRESS`], the server's progress
    /// notifications for this request are forwarded to the sink. (rmcp adds a
    /// progress token to every request itself, so the request is the same
    /// either way; only the forwarding is conditional.)
    ///
    /// A task created by the server is followed to a terminal state. Dropping
    /// the returned future sends `notifications/cancelled` for the in-flight
    /// request (rmcp >= 3.6 does the same for its own helpers) and, once a
    /// task id is known, `tasks/cancel`. Cancelling before the server has
    /// acknowledged the task sends only the former, so a task created
    /// concurrently may live until its TTL.
    #[cfg_attr(feature = "tracing", instrument(name = "mcp_tool.call", skip_all, fields(name = %self.mcp_tool.name)))]
    async fn call(&self, args: Value) -> Result<Vec<ToolResultPart>> {
        let mut params = CallToolRequestParams::new(self.mcp_tool.name.clone());
        if let Value::Object(map) = args {
            params = params.with_arguments(map);
        }
        let sink = CURRENT_PROGRESS.try_with(Arc::clone).ok();
        Ok(self.run(params, sink.as_ref()).await?)
    }
}

impl McpToolAdapter {
    /// Send the call once and resolve whatever the server answers.
    async fn run(
        &self,
        params: CallToolRequestParams,
        sink: Option<&Arc<dyn ProgressSink>>,
    ) -> Result<Vec<ToolResultPart>, McpToolError> {
        let handle = self
            .server
            .send_request_with_option(
                ClientRequest::CallToolRequest(CallToolRequest::new(params)),
                PeerRequestOptions::no_options(),
            )
            .await?;
        // Dropped before a response: tell the server nobody is waiting.
        let mut abandoned = AbandonedRequestGuard::new(self.server.clone(), handle.id.clone());

        // The token is rmcp's, known only now; notifications that raced this
        // point are held by the router and handed over on subscribe.
        let mut subscription = self
            .router
            .as_ref()
            .zip(sink)
            .map(|(router, _)| router.subscribe_progress(handle.progress_token.clone()));

        let response = {
            let mut response = std::pin::pin!(handle.await_response());
            loop {
                let update = async {
                    match subscription.as_mut() {
                        Some(sub) => sub.recv().await,
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    result = &mut response => break result,
                    Some(update) = update => {
                        if let Some(sink) = sink {
                            sink.report(update);
                        }
                    }
                }
            }
        };
        abandoned.disarm();
        // Reports that arrived before the response but were not yet forwarded
        // still belong to this call; later ones find no subscriber.
        if let (Some(sub), Some(sink)) = (subscription.as_mut(), sink) {
            while let Some(update) = sub.try_recv() {
                sink.report(update);
            }
        }
        drop(subscription);

        match response? {
            ServerResult::CallToolResult(result) => map_call_result(result),
            ServerResult::CreateTaskResult(created) => self.follow_task(created, sink).await,
            // MRTR rounds are not supported.
            ServerResult::InputRequiredResult(_) => Err(McpToolError::InputRequiredUnsupported),
            _ => Err(McpToolError::Service(ServiceError::UnexpectedResponse)),
        }
    }

    /// Poll a server-side task until it reaches a terminal state.
    async fn follow_task(
        &self,
        created: CreateTaskResult,
        sink: Option<&Arc<dyn ProgressSink>>,
    ) -> Result<Vec<ToolResultPart>, McpToolError> {
        let task_id = created.task.task_id;
        let mut interval = poll_interval(created.task.poll_interval_ms);
        let mut cancel = TaskCancelGuard::new(self.server.clone(), task_id.clone());
        let waker = self
            .router
            .as_ref()
            .map(|r| r.register_task(task_id.clone()));

        loop {
            match &waker {
                Some(waker) => {
                    tokio::select! {
                        () = tokio::time::sleep(interval) => {}
                        () = waker.notified() => {}
                    }
                }
                None => tokio::time::sleep(interval).await,
            }

            let detailed = self
                .server
                .get_task(GetTaskParams::new(task_id.clone()))
                .await?
                .task;
            interval = poll_interval(detailed.task.poll_interval_ms);

            match detailed.payload {
                TaskPayload::Completed { result } => {
                    cancel.disarm();
                    let result: CallToolResult = serde_json::from_value(Value::Object(result))
                        .map_err(|e| McpToolError::TaskFailed {
                            status: "completed".into(),
                            message: format!("undecodable task result: {e}"),
                        })?;
                    return map_call_result(result);
                }
                TaskPayload::Failed { error } => {
                    cancel.disarm();
                    let message = error
                        .get("message")
                        .and_then(Value::as_str)
                        .map_or_else(|| Value::Object(error.clone()).to_string(), str::to_owned);
                    return Err(McpToolError::TaskFailed {
                        status: "failed".into(),
                        message,
                    });
                }
                TaskPayload::Cancelled => {
                    cancel.disarm();
                    return Err(McpToolError::TaskFailed {
                        status: "cancelled".into(),
                        message: detailed
                            .task
                            .status_message
                            .unwrap_or_else(|| "task was cancelled".into()),
                    });
                }
                TaskPayload::InputRequired { .. } => {
                    // The guard cancels the task when it drops on this return.
                    return Err(McpToolError::TaskFailed {
                        status: "input_required".into(),
                        message: "task requires input, which is not supported".into(),
                    });
                }
                // Working, or a status added later: report and keep polling.
                _ => {
                    if let Some(sink) = sink {
                        sink.report(ProgressUpdate {
                            message: Some(
                                detailed
                                    .task
                                    .status_message
                                    .unwrap_or_else(|| "working".into()),
                            ),
                            ..ProgressUpdate::default()
                        });
                    }
                }
            }
        }
    }
}

/// Server-suggested interval, capped at [`MAX_TASK_POLL`].
fn poll_interval(suggested_ms: Option<u64>) -> Duration {
    suggested_ms
        .map_or(DEFAULT_TASK_POLL, Duration::from_millis)
        .min(MAX_TASK_POLL)
}

/// Sends `notifications/cancelled` for a request that is dropped before its
/// response arrived (agent cancellation).
struct AbandonedRequestGuard {
    peer: ServerSink,
    id: Option<RequestId>,
}

impl AbandonedRequestGuard {
    const REASON: &'static str = "request abandoned by the caller";

    fn new(peer: ServerSink, id: RequestId) -> Self {
        Self { peer, id: Some(id) }
    }

    fn disarm(&mut self) {
        self.id.take();
    }
}

impl Drop for AbandonedRequestGuard {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let peer = self.peer.clone();
        runtime.spawn(async move {
            let notification = CancelledNotification::new(CancelledNotificationParam::new(
                Some(id),
                Some(AbandonedRequestGuard::REASON.to_owned()),
            ));
            let _ = peer.send_notification(notification.into()).await;
        });
    }
}

/// Sends `tasks/cancel` when dropped before the task reached a terminal state
/// (agent cancellation, an unsupported `input_required`, or a transport error).
struct TaskCancelGuard {
    peer: ServerSink,
    task_id: String,
    armed: bool,
}

impl TaskCancelGuard {
    fn new(peer: ServerSink, task_id: String) -> Self {
        Self {
            peer,
            task_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TaskCancelGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let peer = self.peer.clone();
        let task_id = std::mem::take(&mut self.task_id);
        runtime.spawn(async move {
            if let Err(e) = peer
                .cancel_task(CancelTaskParams::new(task_id.clone()))
                .await
            {
                log::debug!("tasks/cancel for {task_id} failed: {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool_with(annotations: Option<Value>) -> RmcpTool {
        let mut v = json!({"name": "t", "inputSchema": {"type": "object"}});
        if let Some(a) = annotations {
            v["annotations"] = a;
        }
        serde_json::from_value(v).expect("valid tool")
    }

    #[test]
    fn read_only_hint_true_is_read_only() {
        assert!(declares_read_only(&tool_with(Some(
            json!({"readOnlyHint": true})
        ))));
    }

    #[test]
    fn read_only_hint_false_or_absent_is_mutating() {
        assert!(!declares_read_only(&tool_with(Some(
            json!({"readOnlyHint": false})
        ))));
        assert!(!declares_read_only(&tool_with(Some(json!({"title": "x"})))));
        assert!(!declares_read_only(&tool_with(None)));
    }

    fn result(v: Value) -> CallToolResult {
        serde_json::from_value(v).expect("valid CallToolResult")
    }

    #[tokio::test]
    async fn unrelated_interactions_survive_input_rejection() {
        use rmcp::RoleClient;
        use rmcp::service::serve_directly;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (client_io, server_io) = tokio::io::duplex(4096);
        let client = serve_directly::<RoleClient, _, _, _, _>((), client_io, None);
        let adapter =
            McpToolAdapter::try_new(tool_with(None), client.peer().clone(), "peer".into())
                .expect("valid peer tool");
        let (reader, mut writer) = tokio::io::split(server_io);
        let mut lines = BufReader::new(reader).lines();
        let peer_call = async {
            let error = adapter
                .call(json!({}))
                .await
                .expect_err("peer task needs input");
            assert!(
                matches!(
                    error.downcast_ref::<McpToolError>(),
                    Some(McpToolError::TaskFailed { status, .. }) if status == "input_required"
                ),
                "peer task should reject additional input: {error:#}"
            );
        };
        let server = async {
            let call = read_peer_request(&mut lines, "tools/call").await;
            let mut task = json!({
                "resultType": "task",
                "taskId": "peer-task",
                "status": "working",
                "createdAt": "2026-01-01T00:00:00Z",
                "lastUpdatedAt": "2026-01-01T00:00:00Z",
                "ttlMs": null,
                "pollIntervalMs": 0,
            });
            let reply = json!({"jsonrpc": "2.0", "id": call["id"], "result": task});
            writer
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();

            let poll = read_peer_request(&mut lines, "tasks/get").await;
            assert_eq!(poll["params"]["taskId"], "peer-task");
            // Reject native input while the peer's task poll is still outstanding.
            assert!(matches!(
                map_native_call_result(
                    json!({"resultType": "input_required", "requestState": "opaque"}),
                    None,
                ),
                Err(NativeToolResultError::InputRequiredUnsupported)
            ));
            task["resultType"] = json!("complete");
            task["status"] = json!("input_required");
            task["inputRequests"] = json!({});
            let reply = json!({"jsonrpc": "2.0", "id": poll["id"], "result": task});
            writer
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();

            let cancel = read_peer_request(&mut lines, "tasks/cancel").await;
            assert_eq!(cancel["params"]["taskId"], "peer-task");
            let reply = json!({"jsonrpc": "2.0", "id": cancel["id"], "result": {}});
            writer
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        };
        tokio::join!(peer_call, server);
        client.cancel().await.expect("peer client shuts down");
    }

    async fn read_peer_request(
        lines: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>,
        expected_method: &str,
    ) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
            .await
            .unwrap_or_else(|_| panic!("peer must send {expected_method}"))
            .expect("read peer request")
            .expect("peer connection still open");
        let frame: Value = serde_json::from_str(&line).expect("valid JSON-RPC request");
        assert_eq!(frame["method"], expected_method, "unexpected peer frame");
        frame
    }

    fn texts(parts: &[ToolResultPart]) -> Vec<&str> {
        parts
            .iter()
            .filter_map(|p| match p {
                ToolResultPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn is_error_becomes_reported_with_server_text() {
        let err = map_call_result(result(json!({
            "content": [{"type": "text", "text": "quota exceeded"}],
            "isError": true
        })))
        .unwrap_err();
        assert!(err.to_string().contains("quota exceeded"));
        let McpToolError::Reported { parts } = err else {
            panic!("expected Reported");
        };
        assert_eq!(texts(&parts), ["quota exceeded"]);
    }

    #[test]
    fn error_flag_absent_or_false_is_success() {
        for v in [
            json!({"content": [{"type": "text", "text": "ok"}]}),
            json!({"content": [{"type": "text", "text": "ok"}], "isError": false}),
        ] {
            assert_eq!(texts(&map_call_result(result(v)).unwrap()), ["ok"]);
        }
    }

    #[test]
    fn reported_without_text_has_generic_message() {
        let err = map_call_result(result(json!({"content": [], "isError": true}))).unwrap_err();
        assert_eq!(err.to_string(), "MCP tool reported an error");
    }

    #[test]
    fn structured_only_is_returned_as_json_text() {
        let parts = map_call_result(result(
            json!({"content": [], "structuredContent": {"temp": 21}}),
        ))
        .unwrap();
        assert_eq!(texts(&parts), [r#"{"temp":21}"#]);
    }

    #[test]
    fn native_error_text_survives_invalid_structured_content() {
        let schema = jsonschema::draft202012::new(&json!({"type": "object"})).unwrap();
        let mut response = json!({
            "isError": true,
            "content": [{"type": "text", "text": "The server could not open the file"}],
            "structuredContent": "an error, not a result object"
        });
        let Err(NativeToolResultError::Reported { parts }) =
            map_native_call_result(response.clone(), Some(&schema))
        else {
            panic!("expected the server's reported error");
        };
        assert_eq!(texts(&parts), ["The server could not open the file"]);
        response["isError"] = json!(false);
        assert!(matches!(
            map_native_call_result(response, Some(&schema)),
            Err(NativeToolResultError::InvalidStructuredContent)
        ));
    }

    #[test]
    fn mixed_media_and_structured_output() {
        const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII=";
        let validator = jsonschema::draft202012::new(&json!({
            "type": "object", "required": ["temp"], "properties": {"temp": {"type": "integer"}}
        }))
        .unwrap();
        let structured = json!({"temp": 21});
        let mixed = json!({
            "resultType": "complete",
            "content": [
                {"type": "text", "text": "21 degrees"},
                {"type": "image", "data": PNG, "mimeType": "image/png"}
            ],
            "structuredContent": structured,
            "_meta": {"private": "ignored"}
        });
        let parts = map_native_call_result(mixed.clone(), Some(&validator)).unwrap();
        let [
            ToolResultPart::Text { text },
            ToolResultPart::Attachment(image),
        ] = parts.as_slice()
        else {
            panic!("expected exactly one text block followed by one image");
        };
        assert_eq!(text, "21 degrees");
        assert_eq!(image.kind, MediaKind::Image);
        assert_eq!(image.media_type().unwrap().to_string(), "image/png");
        let expected = base64::engine::general_purpose::STANDARD
            .decode(PNG)
            .unwrap();
        assert!(matches!(image.source(), MediaSource::Inline { data } if *data == expected));

        let parts =
            map_native_call_result(json!({"structuredContent": structured}), Some(&validator))
                .unwrap();
        assert_eq!(texts(&parts), [structured.to_string()]);

        let mut malformed = mixed.clone();
        malformed["content"][1]["data"] = json!("not base64!");
        assert!(
            matches!(
                map_native_call_result(malformed.clone(), Some(&validator)),
                Err(NativeToolResultError::InvalidMedia)
            ),
            "invalid base64 must not become a successful empty image"
        );
        assert!(matches!(
            &map_call_result(result(malformed)).unwrap()[1],
            ToolResultPart::Attachment(image)
                if matches!(image.source(), MediaSource::Inline { data } if data.is_empty())
        ));

        for invalid in [json!({"temp": "invalid"}), Value::Null] {
            let mut mismatched = mixed.clone();
            mismatched["structuredContent"] = invalid;
            assert!(matches!(
                map_native_call_result(mismatched, Some(&validator)),
                Err(NativeToolResultError::InvalidStructuredContent)
            ));
        }
        let nullable = jsonschema::draft202012::new(&json!({"type": "null"})).unwrap();
        for schema in [None, Some(&nullable)] {
            assert!(
                map_native_call_result(json!({"structuredContent": null}), schema)
                    .unwrap()
                    .is_empty()
            );
        }

        let reported = map_native_call_result(
            json!({"isError": true, "content": [{"type": "text", "text": "unavailable"}]}),
            Some(&validator),
        );
        assert!(matches!(
            reported,
            Err(NativeToolResultError::Reported { parts }) if texts(&parts) == ["unavailable"]
        ));
    }

    #[test]
    fn mixed_media_and_structured_output_validates_native_blocks() {
        let resource = json!({"content": [{"type": "resource", "resource": {
            "uri": "example:text", "text": "body", "mimeType": "invalid"
        }}]});
        let peer = map_call_result(result(resource.clone())).unwrap();
        assert_eq!(texts(&peer), ["body"]);
        assert!(matches!(
            map_native_call_result(resource, None),
            Err(NativeToolResultError::InvalidMedia)
        ));

        for block in [
            json!({"type": "image", "data": "aGk=", "mimeType": "text/plain"}),
            json!({"type": "image", "data": "", "mimeType": "image/png"}),
            json!({"type": "audio", "data": "bad!", "mimeType": "audio/wav"}),
            json!({"type": "audio", "data": "aGk=", "mimeType": "audio/*"}),
            json!({"type": "resource", "resource": {"uri": "example:blob", "blob": "bad!"}}),
        ] {
            assert!(matches!(
                map_native_call_result(json!({"content": [block]}), None),
                Err(NativeToolResultError::InvalidMedia)
            ));
        }

        let parts = map_native_call_result(json!({
            "content": [
                {"type": "hologram", "payload": [{"value": 1, "_meta": "nested"}], "_meta": "block"},
                {"type": "resource", "resource": {"uri": "example:blob", "blob": "aGk="}}
            ],
            "_meta": "result"
        }), None).unwrap();
        let [
            ToolResultPart::Text { text },
            ToolResultPart::Attachment(blob),
        ] = parts.as_slice()
        else {
            panic!("expected safe JSON text followed by a blob attachment");
        };
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            json!({"type": "hologram", "payload": [{"value": 1}]})
        );
        assert!(matches!(blob.source(), MediaSource::Inline { data } if data == b"hi"));
        assert_eq!(
            blob.media_type().unwrap().to_string(),
            "application/octet-stream"
        );

        for invalid in [
            Value::Null,
            json!({"_meta": "not a result"}),
            json!({"content": [{"type": "text"}]}),
            json!({"content": [], "resultType": "task"}),
            json!({"content": [], "resultType": null}),
        ] {
            assert!(matches!(
                map_native_call_result(invalid, None),
                Err(NativeToolResultError::InvalidResult)
            ));
        }
        assert!(matches!(
            map_native_call_result(
                json!({"resultType": "input_required", "requestState": "opaque"}),
                None
            ),
            Err(NativeToolResultError::InputRequiredUnsupported)
        ));
    }

    #[test]
    fn structured_is_not_added_when_content_exists() {
        let parts = map_call_result(result(json!({
            "content": [{"type": "text", "text": "21 degrees"}],
            "structuredContent": {"temp": 21}
        })))
        .unwrap();
        assert_eq!(texts(&parts), ["21 degrees"]);
    }

    #[test]
    fn null_structured_content_is_empty_result() {
        let parts =
            map_call_result(result(json!({"content": [], "structuredContent": null}))).unwrap();
        assert!(parts.is_empty());
    }

    #[test]
    fn reported_parts_use_structured_fallback() {
        let err = map_call_result(result(json!({
            "content": [], "structuredContent": {"code": 7}, "isError": true
        })))
        .unwrap_err();
        assert!(err.to_string().contains(r#"{"code":7}"#));
    }

    // ── ToolResultPart::from_mcp_content ────────────────────────────────

    fn block(v: Value) -> ContentBlock {
        serde_json::from_value(v).expect("valid ContentBlock")
    }

    #[test]
    fn content_text() {
        let part = ToolResultPart::from_mcp_content(block(json!({"type": "text", "text": "hi"})));
        assert!(matches!(part, ToolResultPart::Text { text } if text == "hi"));
    }

    #[test]
    fn content_image_and_audio_decode_inline_bytes() {
        for (ty, kind) in [("image", MediaKind::Image), ("audio", MediaKind::Audio)] {
            let mime = format!("{ty}/x");
            let input = json!({"type": ty, "data": "aGk=", "mimeType": mime});
            let peer = map_call_result(result(json!({"content": [input]}))).unwrap();
            let native = map_native_call_result(json!({"content": [input]}), None).unwrap();
            for parts in [peer, native] {
                let [ToolResultPart::Attachment(media)] = parts.as_slice() else {
                    panic!("expected one attachment for {ty}");
                };
                assert_eq!(media.kind, kind);
                assert_eq!(media.media_type().unwrap().to_string(), mime);
                assert!(matches!(media.source(), MediaSource::Inline { data } if data == b"hi"));
            }
        }
    }

    #[test]
    fn content_embedded_text_resource_is_text() {
        let part = ToolResultPart::from_mcp_content(block(json!({
            "type": "resource",
            "resource": {"uri": "file:///a", "text": "body"}
        })));
        assert!(matches!(part, ToolResultPart::Text { text } if text == "body"));
    }

    #[test]
    fn content_embedded_blob_resource_is_document() {
        let part = ToolResultPart::from_mcp_content(block(json!({
            "type": "resource",
            "resource": {"uri": "file:///a", "blob": "aGk=", "mimeType": "application/pdf"}
        })));
        let ToolResultPart::Attachment(media) = part else {
            panic!("expected attachment");
        };
        assert_eq!(media.kind, MediaKind::Document);
        assert!(matches!(media.source(), MediaSource::Inline { data } if data == b"hi"));
    }

    #[test]
    fn content_resource_link_is_url_attachment() {
        let input = json!({"content": [{
            "type": "resource_link", "uri": "https://e.test/a.png",
            "name": "a", "mimeType": "image/png", "description": "pic"
        }]});
        let peer = map_call_result(result(input.clone())).unwrap();
        let native = map_native_call_result(input, None).unwrap();
        for parts in [peer, native] {
            let [ToolResultPart::Attachment(media)] = parts.as_slice() else {
                panic!("expected one URL attachment");
            };
            assert_eq!(media.kind, MediaKind::Image);
            assert_eq!(media.media_type().unwrap().to_string(), "image/png");
            assert_eq!(media.filename.as_deref(), Some("a"));
            assert_eq!(media.detail.as_deref(), Some("pic"));
            assert!(
                matches!(media.source(), MediaSource::Url { url } if url == "https://e.test/a.png")
            );
        }
    }

    #[test]
    fn unknown_content_is_safe_json_for_native_and_rejected_on_peer_wire() {
        let input = json!({"content": [{"type": "hologram", "payload": 1, "_meta": "private"}]});
        assert!(serde_json::from_value::<CallToolResult>(input.clone()).is_err());

        let native = map_native_call_result(input, None).unwrap();
        let [ToolResultPart::Text { text }] = native.as_slice() else {
            panic!("expected one JSON text part");
        };
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            json!({"type": "hologram", "payload": 1})
        );
    }

    #[test]
    fn malformed_native_results_fail_without_partial_content() {
        for input in [
            json!({"content": {"type": "text", "text": "not an array"}}),
            json!({"content": [], "isError": "false"}),
            json!({"content": [{"type": "text", "text": "first"}, {"text": "missing type"}]}),
            json!({"content": [{"type": ""}]}),
            json!({"content": [{"type": "resource", "resource": {
                "uri": "example:mixed", "text": "text", "blob": "aGk="
            }}]}),
        ] {
            assert!(
                matches!(
                    map_native_call_result(input.clone(), None),
                    Err(NativeToolResultError::InvalidResult)
                ),
                "input: {input}"
            );
        }
    }

    #[test]
    fn invalid_inline_mime_is_rejected_natively_but_opaque_for_peers() {
        let input = json!({"content": [{"type": "image", "data": "aGk=", "mimeType": "image/*"}]});
        assert!(matches!(
            map_native_call_result(input.clone(), None),
            Err(NativeToolResultError::InvalidMedia)
        ));
        let peer = map_call_result(result(input)).unwrap();
        let [ToolResultPart::Attachment(media)] = peer.as_slice() else {
            panic!("expected one opaque peer attachment");
        };
        assert_eq!(media.kind, MediaKind::Other);
        assert!(media.media_type().is_none());
        assert!(matches!(media.source(), MediaSource::Url { url } if url.is_empty()));
    }
}
