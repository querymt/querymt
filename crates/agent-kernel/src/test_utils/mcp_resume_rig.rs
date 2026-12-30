//! The rig of the MCP resume tests: a recording mock provider, stdio MCP server
//! fixtures (a small shell script) and `Rig`, which drives a runtime through the
//! handle. Moved here from `agent/handle/mcp_resume_tests.rs` in task 9.2
//! (verbatim, visibility `pub`): the tests that stay, the five that moved to
//! `acp/mcp_resume_tests.rs` and the mesh tests use one definition.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use crate::acp::protocol::{
    ContentBlock, EnvVariable, Error, McpServer, McpServerStdio, NewSessionRequest, PromptRequest,
    ResumeSessionRequest, ResumeSessionResponse, TextContent,
};
use crate::agent::AgentRuntime;
use crate::agent::agent_config::KernelContext;
use crate::agent::agent_config_builder::AgentConfigBuilder;
use crate::agent::core::SessionRuntime;
use crate::config::McpServerConfig;
use crate::extension::SessionEndpoint;
use crate::send_agent::SendAgent;
use async_trait::async_trait;
use parking_lot::Mutex;
use querymt::LLMParams;
use querymt::LLMProvider;
use querymt::chat::{ChatCall, ChatCapabilities, ChatOutput, FinishReason, Tool};
use querymt::error::LLMError;
use querymt::plugin::{Fut, LLMProviderFactory};
use serde_json::{Value, json};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

// ── Mock provider ───────────────────────────────────────────────────────

/// One model request: the tools it offered and the size of its history.
#[derive(Clone, Debug)]
pub struct Request {
    pub tools: Vec<String>,
    pub messages: usize,
    pub tool_results: Vec<querymt::chat::ToolResult>,
}

#[derive(Clone, Default)]
pub struct Provider {
    pub seen: Arc<Mutex<Vec<Request>>>,
    /// Tool calls to answer the next requests with, one per request
    /// (`id`, tool name, arguments); an empty queue answers with text.
    pub calls: Arc<Mutex<std::collections::VecDeque<(String, String, serde_json::Value)>>>,
    /// While set, the next request waits for `release` (after `started`).
    pub block_next: Arc<AtomicBool>,
    pub started: Arc<Notify>,
    pub release: Arc<Notify>,
}

impl Provider {
    /// The tools of the last request that offered any.
    pub fn last_tools(&self) -> Vec<String> {
        let seen = self.seen.lock();
        let mut tools = seen
            .iter()
            .rev()
            .find(|request| !request.tools.is_empty())
            .expect("a model request")
            .tools
            .clone();
        tools.sort();
        tools
    }

    pub fn requests(&self) -> usize {
        self.seen.lock().len()
    }

    /// Answer the next request with a call `id` of `tool` with `args`.
    pub fn call_next(&self, id: &str, tool: &str, args: serde_json::Value) {
        self.calls
            .lock()
            .push_back((id.to_string(), tool.to_string(), args));
    }
}

#[async_trait]
impl querymt::chat::ChatProvider for Provider {
    fn capabilities(&self) -> ChatCapabilities {
        ChatCapabilities::NONE
    }

    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        self.seen.lock().push(Request {
            tools: call
                .tools
                .unwrap_or_default()
                .iter()
                .map(|tool| tool.function.name.clone())
                .collect(),
            messages: call.messages.len(),
            tool_results: call
                .messages
                .iter()
                .filter_map(|message| match message.payload() {
                    querymt::chat::ChatMessagePayload::Input(parts) => Some(parts),
                    _ => None,
                })
                .flatten()
                .filter_map(|part| match part {
                    querymt::chat::ChatInputPart::ToolResult(result) => Some(result.clone()),
                    _ => None,
                })
                .collect(),
        });
        if self.block_next.swap(false, Ordering::SeqCst) {
            self.started.notify_one();
            self.release.notified().await;
        }
        let call = self.calls.lock().pop_front();
        if let Some((id, name, args)) = call {
            return Ok(ChatOutput::from_projections(
                None,
                None,
                Some(vec![querymt::ToolCall {
                    id,
                    call_type: "function".into(),
                    function: querymt::FunctionCall {
                        name,
                        arguments: args.to_string(),
                    },
                }]),
                None,
                Some(FinishReason::ToolCalls),
            ));
        }
        Ok(ChatOutput::from_projections(
            None,
            Some("done".into()),
            None,
            None,
            Some(FinishReason::Stop),
        ))
    }
}

#[async_trait]
impl querymt::completion::CompletionProvider for Provider {
    async fn complete(
        &self,
        _: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, LLMError> {
        Err(LLMError::NotImplemented("mock".into()))
    }
}

#[async_trait]
impl querymt::embedding::EmbeddingProvider for Provider {
    async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        Err(LLMError::NotImplemented("mock".into()))
    }
}

impl LLMProvider for Provider {
    fn tools(&self) -> Option<&[Tool]> {
        None
    }
}

pub struct Factory(Provider);

impl LLMProviderFactory for Factory {
    fn name(&self) -> &str {
        "mock"
    }

    fn config_schema(&self) -> String {
        "{}".to_string()
    }

    fn from_config(&self, _cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        Ok(Box::new(self.0.clone()))
    }

    fn list_models<'a>(&'a self, _cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        Box::pin(async { Ok(vec!["mock-model".to_string()]) })
    }
}

// ── MCP server fixtures ─────────────────────────────────────────────────

/// A stdio MCP server in POSIX shell: it appends its process id to
/// `$PIDFILE`, optionally sleeps `$STARTUP_DELAY` seconds, answers
/// `initialize` and `tools/list` (one tool named `$TOOL`) and ends with its
/// standard input.
pub const STDIO_SERVER: &str = r#"
echo $$ >> "$PIDFILE"
if [ -n "$STARTUP_DELAY" ]; then sleep "$STARTUP_DELAY"; fi
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      version=$(printf '%s' "$line" | sed -n 's/.*"protocolVersion":"\([^"]*\)".*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"%s","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"0"}}}\n' "$id" "$version"
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"%s","description":"fixture","inputSchema":{"type":"object"}}]}}\n' "$id" "$TOOL"
      ;;
    *'"method":"tools/call"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"ran on %s"}]}}\n' "$id" "$(basename "$PIDFILE" .pids)"
      ;;
  esac
done
"#;

pub fn pid_file(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.pids"))
}

/// The processes the fixture `name` started, oldest first.
pub fn pids(dir: &Path, name: &str) -> Vec<u32> {
    std::fs::read_to_string(pid_file(dir, name))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

pub fn stdio_env(dir: &Path, name: &str, tool: &str, delay: &str) -> Vec<EnvVariable> {
    let mut env = vec![
        EnvVariable::new("PIDFILE", pid_file(dir, name).display().to_string()),
        EnvVariable::new("TOOL", tool),
    ];
    if !delay.is_empty() {
        env.push(EnvVariable::new("STARTUP_DELAY", delay));
    }
    env
}

/// A stdio server named `name` offering the tool `tool`.
pub fn stdio(dir: &Path, name: &str, tool: &str) -> McpServer {
    McpServer::Stdio(
        McpServerStdio::new(name, "sh")
            .args(vec!["-c".to_string(), STDIO_SERVER.to_string()])
            .env(stdio_env(dir, name, tool, "")),
    )
}

// ── Rig ─────────────────────────────────────────────────────────────────

pub struct Rig {
    pub handle: Arc<AgentRuntime>,
    pub config: Arc<KernelContext>,
    pub provider: Provider,
    pub dir: tempfile::TempDir,
    pub _plugins: tempfile::TempDir,
}

impl Rig {
    /// An agent whose configuration provides `agent_servers`.
    pub async fn new(agent_servers: &[McpServer]) -> Self {
        Self::build(agent_servers, |builder| builder).await
    }

    /// Like [`Self::new`], with the handle built by `make` from the
    /// configuration (a composition with extensions).
    pub async fn new_with_handle(
        agent_servers: &[McpServer],
        make: impl FnOnce(Arc<KernelContext>) -> AgentRuntime,
    ) -> Self {
        Self::build_with(agent_servers, |builder| builder, make).await
    }

    /// Like [`Self::new`], with more agent configuration from `customize`.
    pub async fn build(
        agent_servers: &[McpServer],
        customize: impl FnOnce(AgentConfigBuilder) -> AgentConfigBuilder,
    ) -> Self {
        Self::build_with(agent_servers, customize, AgentRuntime::from_config).await
    }

    pub async fn build_with(
        agent_servers: &[McpServer],
        customize: impl FnOnce(AgentConfigBuilder) -> AgentConfigBuilder,
        make: impl FnOnce(Arc<KernelContext>) -> AgentRuntime,
    ) -> Self {
        let provider = Provider::default();
        let plugins = tempfile::tempdir().unwrap();
        let registry = crate::test_utils::mock_plugin_registry_for(
            plugins.path(),
            Arc::new(Factory(provider.clone())),
        )
        .unwrap();
        let storage = Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .unwrap(),
        );
        let builder = AgentConfigBuilder::new(
            Arc::new(registry),
            storage,
            LLMParams::new().provider("mock").model("mock-model"),
        )
        .with_mcp_servers(
            agent_servers
                .iter()
                .map(|server| McpServerConfig::from_acp(server).unwrap())
                .collect(),
        );
        let config = Arc::new(customize(builder).build());
        let handle = make(config.clone());
        Self {
            handle: Arc::new(handle),
            config,
            provider,
            dir: tempfile::tempdir().unwrap(),
            _plugins: plugins,
        }
    }

    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    pub async fn new_session(&self, servers: Vec<McpServer>) -> String {
        self.handle
            .new_session(NewSessionRequest::new(self.dir()).mcp_servers(servers))
            .await
            .expect("new session")
            .session_id
            .to_string()
    }

    pub async fn resume(
        &self,
        session: &str,
        servers: Vec<McpServer>,
    ) -> Result<ResumeSessionResponse, Error> {
        self.handle
            .resume_session(
                ResumeSessionRequest::new(session.to_string(), self.dir()).mcp_servers(servers),
            )
            .await
    }

    pub async fn session_ref(&self, session: &str) -> Arc<dyn SessionEndpoint> {
        crate::agent::session_registry::live_session(&self.handle.registry, session)
            .await
            .expect("the session runs")
    }

    pub async fn runtime(&self, session: &str) -> Arc<SessionRuntime> {
        self.session_ref(session)
            .await
            .local()
            .expect("a local session")
            .runtime()
            .await
            .expect("runtime")
    }

    pub async fn prompt(&self, session: &str, text: &str) {
        let request = PromptRequest::new(
            session.to_string(),
            vec![ContentBlock::Text(TextContent::new(text))],
        );
        tokio::time::timeout(Duration::from_secs(20), self.handle.prompt(request))
            .await
            .expect("the prompt finishes")
            .expect("prompt");
    }

    /// The tools the model is offered on the next turn, sorted.
    pub async fn offered(&self, session: &str) -> Vec<String> {
        self.prompt(session, "which tools?").await;
        self.provider.last_tools()
    }
}

pub fn has(tools: &[String], name: &str) -> bool {
    tools.iter().any(|tool| tool == name)
}

/// The same raw ACP peer script drives SDK stdio, WebSocket and embedded JSON.
pub trait NativeMcpWire {
    fn send_frame(&mut self, frame: Value) -> impl Future<Output = ()>;
    fn read_frame(&mut self) -> impl Future<Output = Value>;
}

struct NativePeer<W> {
    wire: W,
    logical_ids: std::collections::HashSet<String>,
    retired_tool: Option<&'static str>,
}

impl<W: NativeMcpWire> NativePeer<W> {
    async fn request(&mut self, id: u32, method: &str, params: Value) {
        self.wire
            .send_frame(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
    }

    async fn until(&mut self, accept: impl Fn(&Value) -> bool) -> (Value, Vec<Value>) {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut skipped = Vec::new();
            loop {
                let frame = self.wire.read_frame().await;
                if accept(&frame) {
                    return (frame, skipped);
                }
                assert_ne!(
                    frame["method"], "$/cancel_request",
                    "unexpected cancel: {frame}"
                );
                if let Some(tool) = self.retired_tool {
                    assert_ne!(
                        frame["params"]["update"]["toolCallId"], tool,
                        "late update: {frame}"
                    );
                }
                assert!(frame.get("id").is_none(), "unexpected frame: {frame}");
                skipped.push(frame);
            }
        })
        .await
        .expect("expected ACP frame")
    }

    async fn response(&mut self, id: u32) -> (Value, Vec<Value>) {
        let (frame, skipped) = self.until(|frame| frame.get("id").is_some()).await;
        assert_eq!(frame["id"], id, "{frame}");
        assert!(frame.get("method").is_none(), "{frame}");
        (frame, skipped)
    }

    async fn native(&mut self, method: &str) -> Value {
        let (frame, _) = self.until(|frame| frame.get("id").is_some()).await;
        assert_eq!(frame["method"], "mcp/message", "{frame}");
        let params = &frame["params"];
        assert_eq!(params["method"], method, "{frame}");
        assert_eq!(params["serverId"], "p7");
        assert_ne!(params["requestId"], frame["id"]);
        assert!(
            self.logical_ids
                .insert(params["requestId"].as_str().unwrap().into())
        );
        let meta = &params["params"]["_meta"];
        assert_eq!(
            meta["io.modelcontextprotocol/protocolVersion"],
            "2026-07-28"
        );
        assert_eq!(
            meta["io.modelcontextprotocol/clientCapabilities"],
            json!({})
        );
        assert_eq!(
            meta["io.modelcontextprotocol/clientInfo"]["name"],
            "QueryMT"
        );
        assert!(meta["io.modelcontextprotocol/clientInfo"]["version"].is_string());
        frame
    }

    async fn reply(&mut self, request: &Value, result: Value) {
        self.wire
            .send_frame(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}))
            .await;
    }

    async fn outer_error(&mut self, request: &Value, code: i32) {
        self.wire
            .send_frame(json!({"jsonrpc": "2.0", "id": request["id"],
                "error": {"code": code, "message": "fixture error"}}))
            .await;
    }

    async fn progress(&mut self, call: &Value, progress: u32, message: &str) {
        let params = &call["params"];
        let token = &params["params"]["_meta"]["progressToken"];
        assert!(token.is_string());
        self.wire
            .send_frame(json!({"jsonrpc": "2.0", "method": "mcp/message", "params": {
                "serverId": params["serverId"], "requestId": params["requestId"],
                "method": "notifications/progress", "params": {
                    "progressToken": token, "progress": progress, "total": 10, "message": message
                }
            }}))
            .await;
    }

    async fn prompt(&mut self, id: u32, session: &Value) {
        self.request(
            id,
            "session/prompt",
            json!({"sessionId": session,
            "prompt": [{"type": "text", "text": "Run the probe"}]}),
        )
        .await;
    }
}

fn terminal_updates(frames: &[Value], tool_id: &str, status: &str) -> usize {
    frames
        .iter()
        .filter(|frame| {
            let update = &frame["params"]["update"];
            frame["method"] == "session/update"
                && update["toolCallId"] == tool_id
                && update["status"] == status
        })
        .count()
}

impl<W: NativeMcpWire> NativeMcpWire for &mut W {
    async fn send_frame(&mut self, frame: Value) {
        (**self).send_frame(frame).await;
    }

    async fn read_frame(&mut self) -> Value {
        (**self).read_frame().await
    }
}

pub async fn exercise_native_mcp_wire(wire: impl NativeMcpWire, rig: &Rig) {
    let mut peer = NativePeer {
        wire,
        logical_ids: Default::default(),
        retired_tool: None,
    };
    peer.request(1, "initialize", json!({"protocolVersion": 1}))
        .await;
    let (initialize, _) = peer.response(1).await;
    assert_eq!(initialize["result"]["protocolVersion"], 1);
    assert_eq!(
        initialize["result"]["agentCapabilities"]["mcpCapabilities"]["acp"], true,
        "usable duplex ACP v1 connections advertise native MCP"
    );
    peer.request(
        2,
        "session/new",
        json!({"cwd": rig.dir(), "mcpServers": [
            {"type": "acp", "name": "project", "serverId": "p7"}
        ]}),
    )
    .await;
    let discover = peer.native("server/discover").await;
    peer.request(
        20,
        "mcp/message",
        json!({"serverId": "p7", "requestId": "reverse", "method": "tools/list"}),
    )
    .await;
    assert_eq!(peer.response(20).await.0["error"]["code"], -32600);
    peer.reply(&discover, json!({"result": {
        "supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}},
        "serverInfo": {"name": "fixture", "version": "1"}, "ttlMs": 60000, "cacheScope": "private"
    }})).await;
    let list = peer.native("tools/list").await;
    for frame in [&discover, &list] {
        assert!(frame["params"].get("sessionId").is_none());
        assert!(frame["params"].get("toolCallId").is_none());
    }
    peer.reply(
        &list,
        json!({"result": {
            "tools": [{"name": "native_probe", "inputSchema": {"type": "object"}}],
            "ttlMs": 60000, "cacheScope": "private"
        }}),
    )
    .await;
    let session = peer.response(2).await.0["result"]["sessionId"].clone();
    assert!(session.is_string());

    rig.provider
        .call_next("reported-call", "native_probe", json!({"value": 7}));
    peer.prompt(3, &session).await;
    let call = peer.native("tools/call").await;
    assert_eq!(call["params"]["sessionId"], session);
    assert_eq!(call["params"]["toolCallId"], "reported-call");
    assert_eq!(call["params"]["params"]["name"], "native_probe");
    assert_eq!(call["params"]["params"]["arguments"], json!({"value": 7}));
    peer.progress(&call, 3, "reading").await;
    peer.until(|frame| {
        let update = &frame["params"]["update"];
        frame["method"] == "session/update"
            && update["toolCallId"] == "reported-call"
            && update["status"] == "in_progress"
            && update["content"][0]["content"]["text"] == "reading (30%)"
    })
    .await;
    peer.reply(&call, json!({"result": {"resultType": "complete", "content": [{"type": "text", "text": "probe done"}]}})).await;
    let (response, frames) = peer.response(3).await;
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert_eq!(terminal_updates(&frames, "reported-call", "completed"), 1);
    assert_eq!(
        rig.provider.seen.lock().last().unwrap().tool_results[0].parts[0].as_text(),
        Some("probe done")
    );

    // Only the current outer unavailable code retires an otherwise callable server.
    for (id, code, inner) in [(4, -32002, true), (5, -32004, false), (6, -33001, false)] {
        rig.provider
            .call_next("failed-call", "native_probe", json!({}));
        peer.prompt(id, &session).await;
        let call = peer.native("tools/call").await;
        if inner {
            peer.reply(
                &call,
                json!({"error": {"code": code, "message": "inner", "data": null}}),
            )
            .await;
        } else {
            peer.outer_error(&call, code).await;
        }
        let (response, frames) = peer.response(id).await;
        assert_eq!(response["result"]["stopReason"], "end_turn");
        assert_eq!(terminal_updates(&frames, "failed-call", "failed"), 1);
    }

    rig.provider
        .call_next("cancelled-call", "native_probe", json!({}));
    peer.prompt(7, &session).await;
    let call = peer.native("tools/call").await;
    peer.wire
        .send_frame(
            json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}}),
        )
        .await;
    let (cancel, mut before_cancel) = peer
        .until(|frame| frame["method"] == "$/cancel_request")
        .await;
    assert_eq!(cancel["params"]["requestId"], call["id"]);
    assert_ne!(cancel["params"]["requestId"], call["params"]["requestId"]);
    let (response, frames) = peer.response(7).await;
    assert_eq!(response["result"]["stopReason"], "cancelled");
    before_cancel.extend(frames);
    assert_eq!(
        terminal_updates(&before_cancel, "cancelled-call", "failed"),
        1
    );
    peer.retired_tool = Some("cancelled-call");
    peer.outer_error(&call, -32800).await;
    peer.progress(&call, 10, "late").await;
    peer.reply(&call, json!({"result": {"content": []}})).await;

    rig.provider
        .call_next("released-call", "native_probe", json!({}));
    peer.prompt(8, &session).await;
    let released = peer.native("tools/call").await;
    peer.outer_error(&released, -32002).await;
    let (response, frames) = peer.response(8).await;
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert_eq!(terminal_updates(&frames, "released-call", "failed"), 1);
    peer.prompt(9, &session).await;
    let (response, _) = peer.response(9).await;
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert!(!has(&rig.provider.last_tools(), "native_probe"));
}

/// The HTTP fixture requires its declared header on every HTTP request.
/// The test holds its list response in one run and adds native to a ready peer set in the other.
#[cfg(unix)]
pub async fn exercise_existing_mcp_clients_coexist(wire: impl NativeMcpWire, rig: &Rig) {
    use crate::acp::protocol::{HttpHeader, McpServerHttp};
    use crate::test_utils::mcp_harness::HttpHarness;
    use std::sync::atomic::Ordering;

    let http = HttpHarness::start_tools(&["echo", "structured"], "fixture").await;
    let http_server = McpServer::Http(
        McpServerHttp::new("remote", &http.url)
            .headers(vec![HttpHeader::new("X-Fixture", "fixture")]),
    );
    let local = stdio(rig.dir(), "local", "echo");
    let mut peer = NativePeer {
        wire,
        logical_ids: Default::default(),
        retired_tool: None,
    };
    peer.request(1, "initialize", json!({"protocolVersion": 1}))
        .await;
    assert_eq!(peer.response(1).await.0["result"]["protocolVersion"], 1);

    for (http_first, native_first) in [(true, false), (false, true)] {
        let mut servers = vec![http_server.clone(), local.clone()];
        if !http_first {
            servers.reverse();
        }
        let winner = if http_first {
            "from HTTP"
        } else {
            "ran on local"
        };
        let declarations = json!(servers);
        peer.request(
            2,
            "session/new",
            json!({"cwd": rig.dir(), "mcpServers": declarations}),
        )
        .await;
        let session = peer.response(2).await.0["result"]["sessionId"].clone();
        assert!(session.is_string());
        peer_call(&mut peer, rig, &session, 3, winner).await;
        peer.prompt(4, &session).await;
        assert_eq!(peer.response(4).await.0["result"]["stopReason"], "end_turn");
        assert!(!has(&rig.provider.last_tools(), "structured"));

        // For the native-first completion, stage the same declaration order on an empty
        // actor. Hold the HTTP list until a second native operation proves discovery ran.
        let (session, release_list) = if native_first {
            peer.request(
                5,
                "session/new",
                json!({"cwd": rig.dir(), "mcpServers": []}),
            )
            .await;
            (
                peer.response(5).await.0["result"]["sessionId"].clone(),
                Some(http.hold_next_list()),
            )
        } else {
            (session, None)
        };
        let lists_before = http.log.list_tools_calls.load(Ordering::SeqCst);
        let calls_before = http.log.calls.lock().len();
        let mut mixed = declarations.as_array().unwrap().clone();
        mixed.insert(
            1,
            json!({"type": "acp", "name": "project", "serverId": "p7"}),
        );
        peer.request(
            6,
            "session/resume",
            json!({"sessionId": session, "cwd": rig.dir(), "mcpServers": mixed}),
        )
        .await;
        let discover = peer.native("server/discover").await;
        peer.reply(
            &discover,
            json!({"result": {
                "supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}},
                "serverInfo": {"name": "fixture", "version": "1"},
                "ttlMs": 60000, "cacheScope": "private"
            }}),
        )
        .await;
        let list = peer.native("tools/list").await;
        peer.reply(
            &list,
            json!({"result": {
                "tools": [{"name": "echo", "inputSchema": {"type": "object"}},
                          {"name": "native_probe", "inputSchema": {"type": "object"}}],
                "nextCursor": "last", "ttlMs": 60000, "cacheScope": "private"
            }}),
        )
        .await;
        let last = peer.native("tools/list").await;
        assert_eq!(last["params"]["params"]["cursor"], "last");
        peer.reply(
            &last,
            json!({"result": {"tools": [], "ttlMs": 60000, "cacheScope": "private"}}),
        )
        .await;
        if let Some(release) = release_list {
            // Withdrawal of this gate is explicit, never a wall-clock race between peers.
            release.notify_one();
        }
        let resumed = peer.response(6).await.0;
        assert!(resumed["result"].is_object(), "{resumed}");
        assert_eq!(
            http.log.list_tools_calls.load(Ordering::SeqCst),
            lists_before + usize::from(native_first)
        );

        peer_call(&mut peer, rig, &session, 7, winner).await;
        assert_eq!(
            http.log.calls.lock().len(),
            calls_before + usize::from(http_first)
        );
        assert!(!has(&rig.provider.last_tools(), "structured"));
        rig.provider.call_next("native", "native_probe", json!({}));
        peer.prompt(8, &session).await;
        let call = peer.native("tools/call").await;
        assert_eq!(call["params"]["params"]["name"], "native_probe");
        peer.reply(&call, json!({"result": {"content": []}})).await;
        assert_eq!(peer.response(8).await.0["result"]["stopReason"], "end_turn");
    }
}

#[cfg(unix)]
async fn peer_call<W: NativeMcpWire>(
    peer: &mut NativePeer<W>,
    rig: &Rig,
    session: &Value,
    id: u32,
    expected: &str,
) {
    rig.provider
        .call_next("peer", "echo", json!({"text": "from HTTP"}));
    peer.prompt(id, session).await;
    let (response, frames) = peer.response(id).await;
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert_eq!(terminal_updates(&frames, "peer", "completed"), 1);
    let seen = rig.provider.seen.lock();
    let result = &seen.last().unwrap().tool_results[0];
    assert!(!result.is_error);
    assert_eq!(result.parts[0].as_text(), Some(expected));
}

/// One native registration, with independent counts for setup and execution.
#[derive(Default)]
pub struct NativeFixture {
    pub operations: Mutex<Vec<&'static str>>,
    pub extra_tool: Option<&'static str>,
}

impl NativeFixture {
    pub fn scope(self: &Arc<Self>) -> crate::agent::native_mcp::NativeMcpScope {
        crate::agent::native_mcp::NativeMcpScope::new(
            self.clone(),
            tokio_util::sync::CancellationToken::new(),
        )
    }

    pub fn servers() -> Vec<McpServer> {
        vec![McpServer::Acp(crate::acp::protocol::McpServerAcp::new(
            "project",
            "project-registration",
        ))]
    }
}

#[async_trait]
impl crate::agent::native_mcp::NativeMcpPort for NativeFixture {
    fn admit_registrations(
        &self,
        declarations: &[crate::acp::protocol::McpServerAcp],
    ) -> Result<(), Error> {
        assert_eq!(declarations.len(), 1);
        assert_eq!(declarations[0].name, "project");
        assert_eq!(declarations[0].server_id.0.as_ref(), "project-registration");
        Ok(())
    }

    async fn request(
        &self,
        server: &crate::acp::protocol::McpServerAcpId,
        operation: crate::agent::native_mcp::NativeMcpOperation,
    ) -> Result<serde_json::Value, crate::agent::native_mcp::NativeMcpFailure> {
        use crate::agent::native_mcp::NativeMcpMethod::*;
        use serde_json::json;

        assert_eq!(server.0.as_ref(), "project-registration");
        self.operations.lock().push(match operation.method {
            Discover => "discover",
            ListTools => "list",
            CallTool => "call",
        });
        Ok(match operation.method {
            Discover => json!({
                "supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}},
                "ttlMs": 60000, "cacheScope": "private"
            }),
            ListTools => {
                let tools: Vec<_> = std::iter::once("inspect_project")
                    .chain(self.extra_tool)
                    .map(|name| json!({"name": name, "inputSchema": {"type": "object"}}))
                    .collect();
                json!({"tools": tools, "ttlMs": 60000, "cacheScope": "private"})
            }
            CallTool => json!({"content": [{"type": "text", "text": "inspected"}]}),
        })
    }
}
