//! Replacing the client-supplied MCP servers of a running session through
//! `session/resume` (spec `session-mcp-servers`, design D1), driven through
//! the handle with a recording mock provider, real stdio MCP server
//! processes (a small shell script) and an HTTP MCP server fixture.
//!
//! Tests that start the shell-script servers (or use `ps`, `kill`, POSIX
//! permissions) are Unix only; the ones on the HTTP fixture run everywhere.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use super::LocalAgentHandle;
use crate::acp::protocol::{
    CloseSessionRequest, ContentBlock, EnvVariable, Error, HttpHeader, LoadSessionRequest,
    McpServer, McpServerHttp, McpServerStdio, NewSessionRequest, PromptRequest,
    ResumeSessionRequest, ResumeSessionResponse, TextContent,
};
use crate::agent::agent_config::AgentConfig;
use crate::agent::agent_config_builder::AgentConfigBuilder;
use crate::agent::core::SessionRuntime;
use crate::agent::remote::SessionActorRef;
use crate::config::McpServerConfig;
use crate::send_agent::SendAgent;
use async_trait::async_trait;
use parking_lot::Mutex;
use querymt::LLMParams;
use querymt::LLMProvider;
use querymt::chat::{ChatCall, ChatCapabilities, ChatOutput, FinishReason, Tool};
use querymt::error::LLMError;
use querymt::plugin::{Fut, LLMProviderFactory};
use querymt_agent_core::events::AgentEventKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

// ── Mock provider ───────────────────────────────────────────────────────

/// One model request: the tools it offered and the size of its history.
#[derive(Clone, Debug)]
struct Request {
    tools: Vec<String>,
    messages: usize,
}

#[derive(Clone, Default)]
struct Provider {
    seen: Arc<Mutex<Vec<Request>>>,
    /// Tool calls to answer the next requests with, one per request
    /// (`id`, tool name, arguments); an empty queue answers with text.
    calls: Arc<Mutex<std::collections::VecDeque<(String, String, serde_json::Value)>>>,
    /// While set, the next request waits for `release` (after `started`).
    block_next: Arc<AtomicBool>,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

impl Provider {
    /// The tools of the last request that offered any.
    fn last_tools(&self) -> Vec<String> {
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

    fn requests(&self) -> usize {
        self.seen.lock().len()
    }

    /// Answer the next request with a call `id` of `tool` with `args`.
    fn call_next(&self, id: &str, tool: &str, args: serde_json::Value) {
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

struct Factory(Provider);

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
const STDIO_SERVER: &str = r#"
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

/// Like [`STDIO_SERVER`], and it announces `notifications/tools/list_changed`
/// once `$TRIGGER` exists; from then on `tools/list` answers with the tool
/// named in `$TOOL_FILE`.
const ANNOUNCING_SERVER: &str = r#"
echo $$ >> "$PIDFILE"
( while [ ! -e "$TRIGGER" ]; do sleep 0.05; done
  printf '{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}\n' ) &
poller=$!
trap 'kill $poller 2>/dev/null' EXIT
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      version=$(printf '%s' "$line" | sed -n 's/.*"protocolVersion":"\([^"]*\)".*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"%s","capabilities":{"tools":{"listChanged":true}},"serverInfo":{"name":"fixture","version":"0"}}}\n' "$id" "$version"
      ;;
    *'"method":"tools/list"'*)
      tool="$TOOL"
      if [ -e "$TRIGGER" ]; then tool=$(cat "$TOOL_FILE"); fi
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"%s","description":"fixture","inputSchema":{"type":"object"}}]}}\n' "$id" "$tool"
      ;;
  esac
done
"#;

fn pid_file(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.pids"))
}

/// The processes the fixture `name` started, oldest first.
fn pids(dir: &Path, name: &str) -> Vec<u32> {
    std::fs::read_to_string(pid_file(dir, name))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

fn stdio_env(dir: &Path, name: &str, tool: &str, delay: &str) -> Vec<EnvVariable> {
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
fn stdio(dir: &Path, name: &str, tool: &str) -> McpServer {
    McpServer::Stdio(
        McpServerStdio::new(name, "sh")
            .args(vec!["-c".to_string(), STDIO_SERVER.to_string()])
            .env(stdio_env(dir, name, tool, "")),
    )
}

/// Like [`stdio`], answering the handshake only after `delay` seconds.
fn slow_stdio(dir: &Path, name: &str, tool: &str, delay: &str) -> McpServer {
    McpServer::Stdio(
        McpServerStdio::new(name, "sh")
            .args(vec!["-c".to_string(), STDIO_SERVER.to_string()])
            .env(stdio_env(dir, name, tool, delay)),
    )
}

/// Whether process `pid` still runs (a zombie does not).
fn alive(pid: u32) -> bool {
    let out = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps");
    let stat = String::from_utf8_lossy(&out.stdout);
    let stat = stat.trim();
    !stat.is_empty() && !stat.starts_with('Z')
}

async fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..250 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for: {what}");
}

/// An HTTP MCP server offering one tool, recording the JSON-RPC method and
/// the `X-Fixture` header of every request.
struct HttpFixture {
    url: String,
    headers: Arc<Mutex<Vec<(String, String)>>>,
    down: Arc<AtomicBool>,
}

impl HttpFixture {
    async fn start(tool: &'static str) -> Self {
        use axum::{
            Router, extract::State, http::HeaderMap, response::IntoResponse, routing::post,
        };
        type Shared = (
            Arc<Mutex<Vec<(String, String)>>>,
            Arc<AtomicBool>,
            &'static str,
        );
        let headers = Arc::new(Mutex::new(Vec::new()));
        let down = Arc::new(AtomicBool::new(false));
        async fn mcp(
            State((seen, down, tool)): State<Shared>,
            headers: HeaderMap,
            body: axum::body::Bytes,
        ) -> axum::response::Response {
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            seen.lock().push((
                body.get("method")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_string(),
                headers
                    .get("x-fixture")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string(),
            ));
            if down.load(Ordering::SeqCst) {
                return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            let payload = match body.get("method").and_then(|m| m.as_str()) {
                Some("initialize") => serde_json::json!({"jsonrpc": "2.0", "id": body["id"],
                    "result": {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}},
                        "serverInfo": {"name": "fixture", "version": "0"}}}),
                Some("tools/list") => serde_json::json!({"jsonrpc": "2.0", "id": body["id"],
                    "result": {"tools": [{"name": tool, "inputSchema": {"type": "object"}}]}}),
                Some("tools/call") => serde_json::json!({"jsonrpc": "2.0", "id": body["id"],
                    "result": {"content": [{"type": "text", "text": "called"}]}}),
                Some(m) if m.starts_with("notifications/") => {
                    return axum::http::StatusCode::ACCEPTED.into_response();
                }
                _ => serde_json::json!({"jsonrpc": "2.0", "id": body["id"], "result": {}}),
            };
            axum::Json(payload).into_response()
        }
        let app = Router::new().route("/mcp", post(mcp)).with_state((
            headers.clone(),
            down.clone(),
            tool,
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url: format!("http://{addr}/mcp"),
            headers,
            down,
        }
    }

    /// The server `name` pointing here, sending `value` in `X-Fixture`.
    fn server(&self, name: &str, value: &str) -> McpServer {
        McpServer::Http(
            McpServerHttp::new(name, self.url.clone())
                .headers(vec![HttpHeader::new("X-Fixture", value)]),
        )
    }

    /// `(method, X-Fixture value)` of every request so far.
    fn seen(&self) -> Vec<(String, String)> {
        self.headers.lock().clone()
    }
}

// ── Rig ─────────────────────────────────────────────────────────────────

struct Rig {
    handle: Arc<LocalAgentHandle>,
    config: Arc<AgentConfig>,
    provider: Provider,
    dir: tempfile::TempDir,
    _plugins: tempfile::TempDir,
}

impl Rig {
    /// An agent whose configuration provides `agent_servers`.
    async fn new(agent_servers: &[McpServer]) -> Self {
        Self::build(agent_servers, |builder| builder).await
    }

    /// Like [`Self::new`], with more agent configuration from `customize`.
    async fn build(
        agent_servers: &[McpServer],
        customize: impl FnOnce(AgentConfigBuilder) -> AgentConfigBuilder,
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
        Self {
            handle: Arc::new(LocalAgentHandle::from_config(config.clone())),
            config,
            provider,
            dir: tempfile::tempdir().unwrap(),
            _plugins: plugins,
        }
    }

    fn dir(&self) -> &Path {
        self.dir.path()
    }

    async fn new_session(&self, servers: Vec<McpServer>) -> String {
        self.handle
            .new_session(NewSessionRequest::new(self.dir()).mcp_servers(servers))
            .await
            .expect("new session")
            .session_id
            .to_string()
    }

    async fn resume(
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

    async fn session_ref(&self, session: &str) -> SessionActorRef {
        crate::agent::session_registry::live_session(&self.handle.registry, session)
            .await
            .expect("the session runs")
    }

    async fn runtime(&self, session: &str) -> Arc<SessionRuntime> {
        self.session_ref(session)
            .await
            .runtime()
            .await
            .expect("runtime")
    }

    async fn prompt(&self, session: &str, text: &str) {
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
    async fn offered(&self, session: &str) -> Vec<String> {
        self.prompt(session, "which tools?").await;
        self.provider.last_tools()
    }
}

/// The `querymt/session/toolsChanged` notifications of `session` that the
/// connection of `events` would send, among the events received so far.
fn tools_changed_for(
    events: &mut tokio::sync::broadcast::Receiver<Arc<querymt_agent_core::events::EventEnvelope>>,
    session: &str,
) -> Vec<serde_json::Value> {
    let mut translator = crate::acp::shared::AcpLiveEventTranslator::new();
    let mut notifications = Vec::new();
    while let Ok(event) = events.try_recv() {
        if event.session_id() == session && matches!(event.kind(), AgentEventKind::ToolsChanged) {
            notifications.extend(translator.translate_notifications(&event));
        }
    }
    notifications
}

/// Wait until a `ToolsChanged` of `session` arrives.
async fn next_tools_changed(
    events: &mut tokio::sync::broadcast::Receiver<Arc<querymt_agent_core::events::EventEnvelope>>,
    session: &str,
) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.expect("the event stream is open");
            if event.session_id() == session && matches!(event.kind(), AgentEventKind::ToolsChanged)
            {
                return;
            }
        }
    })
    .await
    .expect("a ToolsChanged event arrives");
}

fn has(tools: &[String], name: &str) -> bool {
    tools.iter().any(|tool| tool == name)
}

/// `(server, kind)` of `_meta.querymt.skippedMcpServers`.
fn skipped(response: &ResumeSessionResponse) -> Vec<(String, String)> {
    response
        .meta
        .as_ref()
        .and_then(|meta| meta.get("querymt"))
        .and_then(|querymt| querymt.get("skippedMcpServers"))
        .and_then(|list| list.as_array())
        .map(|list| {
            list.iter()
                .map(|entry| {
                    (
                        entry["server_name"].as_str().unwrap().to_string(),
                        entry["kind"].as_str().unwrap().to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn actor_id(session_ref: &SessionActorRef) -> kameo::actor::ActorId {
    match session_ref {
        SessionActorRef::Local(actor) => actor.id(),
        #[cfg(feature = "remote")]
        _ => panic!("remote"),
    }
}

// ── session-mcp-servers scenarios ───────────────────────────────────────

/// Server added on resume.
#[cfg(unix)]
#[tokio::test]
async fn server_added_on_resume() {
    let rig = Rig::new(&[]).await;
    let session = rig.new_session(vec![]).await;
    assert!(!has(&rig.offered(&session).await, "docs_tool"));

    rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect("resume");

    assert!(has(&rig.offered(&session).await, "docs_tool"));
}

/// Server removed on resume: the process ends and its tools go.
#[cfg(unix)]
#[tokio::test]
async fn server_removed_on_resume() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![
            stdio(rig.dir(), "docs", "docs_tool"),
            stdio(rig.dir(), "search", "search_tool"),
        ])
        .await;
    let tools = rig.offered(&session).await;
    assert!(has(&tools, "docs_tool") && has(&tools, "search_tool"));
    let search_pid = pids(rig.dir(), "search")[0];
    assert!(alive(search_pid));
    let search_peer = rig
        .runtime(&session)
        .await
        .mcp_servers
        .peer("search")
        .unwrap();

    rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect("resume");

    let tools = rig.offered(&session).await;
    assert!(has(&tools, "docs_tool") && !has(&tools, "search_tool"));
    assert!(search_peer.is_transport_closed());
    eventually("the search process to exit", || !alive(search_pid)).await;
}

/// Server settings changed on resume: the old connection is closed and the
/// new one is made with the new header value.
#[tokio::test]
async fn server_settings_changed_on_resume() {
    let rig = Rig::new(&[]).await;
    let docs = HttpFixture::start("docs_tool").await;
    let session = rig.new_session(vec![docs.server("docs", "old")]).await;
    let old_peer = rig
        .runtime(&session)
        .await
        .mcp_servers
        .peer("docs")
        .unwrap();
    assert!(docs.seen().iter().all(|(_, value)| value == "old"));
    let before = docs.seen().len();

    rig.resume(&session, vec![docs.server("docs", "new")])
        .await
        .expect("resume");
    assert!(
        old_peer.is_transport_closed(),
        "the old connection is closed"
    );

    // The next turn calls `docs`: the call carries the new header value.
    let mut events = rig.config.subscribe_events();
    rig.provider
        .call_next("call-docs", "docs_tool", serde_json::json!({}));
    rig.prompt(&session, "call docs").await;
    let (is_error, result) = tool_end(&until_tool_end(&mut events, "call-docs").await);
    assert!(!is_error && result.contains("called"), "{result}");
    let after = docs.seen()[before..].to_vec();
    assert!(
        after
            .iter()
            .any(|(method, value)| method == "tools/call" && value == "new"),
        "{after:?}"
    );
    assert!(after.iter().all(|(_, value)| value == "new"), "{after:?}");
}

/// Conversation continues after a server change: same session, earlier
/// history, mode and model.
#[cfg(unix)]
#[tokio::test]
async fn conversation_continues_after_a_server_change() {
    let rig = Rig::new(&[]).await;
    let session = rig.new_session(vec![]).await;
    let session_ref = rig.session_ref(&session).await;
    session_ref
        .set_mode(crate::agent::core::AgentMode::Plan)
        .await
        .expect("mode");
    rig.prompt(&session, "first question").await;
    let first = rig.provider.requests();
    let history_before = rig.provider.seen.lock()[first - 1].messages;
    let store = rig.config.provider.history_store();
    let model_before = store
        .get_session_llm_config(&session)
        .await
        .unwrap()
        .unwrap();

    rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect("resume");
    rig.prompt(&session, "second question").await;

    let last = rig.provider.seen.lock().last().unwrap().clone();
    assert!(
        last.messages > history_before,
        "the earlier history is sent too"
    );
    assert!(has(&last.tools, "docs_tool"));
    assert_eq!(
        rig.session_ref(&session).await.get_mode().await.unwrap(),
        crate::agent::core::AgentMode::Plan
    );
    let model_after = store
        .get_session_llm_config(&session)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(model_after.id, model_before.id);
}

/// Unchanged servers keep their connection: the processes are the same.
#[cfg(unix)]
#[tokio::test]
async fn unchanged_servers_keep_their_connection() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(&[stdio(dir.path(), "linear", "linear_tool")]).await;
    let session = rig
        .new_session(vec![stdio(dir.path(), "docs", "docs_tool")])
        .await;
    let docs_pid = pids(dir.path(), "docs");
    let linear_pid = pids(dir.path(), "linear");
    assert_eq!((docs_pid.len(), linear_pid.len()), (1, 1));

    rig.resume(
        &session,
        vec![
            stdio(dir.path(), "docs", "docs_tool"),
            stdio(dir.path(), "search", "search_tool"),
        ],
    )
    .await
    .expect("resume");

    assert_eq!(pids(dir.path(), "docs"), docs_pid, "docs was not restarted");
    assert_eq!(
        pids(dir.path(), "linear"),
        linear_pid,
        "linear was not restarted"
    );
    assert_eq!(pids(dir.path(), "search").len(), 1);
    assert!(alive(docs_pid[0]) && alive(linear_pid[0]));
    let tools = rig.offered(&session).await;
    assert!(has(&tools, "docs_tool") && has(&tools, "linear_tool") && has(&tools, "search_tool"));
}

/// Session approvals are kept: the actor and its runtime are the same, so
/// what the user allowed for the rest of the session is still allowed (the
/// tool call consults `SessionRuntime.session_grants`).
#[cfg(unix)]
#[tokio::test]
async fn session_approvals_are_kept() {
    let permissions: crate::config::PermissionsConfig =
        serde_json::from_value(serde_json::json!({ "ask": ["shell"], "timeout_sec": 5 })).unwrap();
    let rig = Arc::new(
        Rig::build(&[], |builder| {
            builder.with_permissions(permissions.to_permissions())
        })
        .await,
    );
    let session = rig.new_session(vec![]).await;
    let actor = actor_id(&rig.session_ref(&session).await);
    let mut events = rig.config.subscribe_events();

    // The user allows `shell` for the rest of the session.
    rig.provider.call_next(
        "call-1",
        "shell",
        serde_json::json!({ "command": "echo first" }),
    );
    let turn = {
        let (rig, session) = (rig.clone(), session.clone());
        tokio::spawn(async move { rig.prompt(&session, "run it").await })
    };
    let permission = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let pending = rig.config.pending_elicitations.lock().await;
            if let Some(id) = pending.keys().next() {
                break id.clone();
            }
            drop(pending);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("no permission request became pending within 10 seconds");
    crate::elicitation::resolve_in_map(
        &rig.config.pending_elicitations,
        Some(&session),
        &permission,
        "conn-1",
        None,
        crate::elicitation::ElicitationResponse::permission_selected("allow_session"),
    )
    .await
    .expect("answer the permission request");
    turn.await.unwrap();
    let first = until_tool_end(&mut events, "call-1").await;
    assert_eq!(permission_requests(&first), 1, "the first call asks");
    let (is_error, result) = tool_end(&first);
    assert!(!is_error && result.contains("first"), "{result}");

    // A resume adds `docs`.
    rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect("resume");
    assert_eq!(
        actor_id(&rig.session_ref(&session).await),
        actor,
        "same actor"
    );

    // The next turn calls `shell`: it runs without asking again.
    rig.provider.call_next(
        "call-2",
        "shell",
        serde_json::json!({ "command": "echo second" }),
    );
    rig.prompt(&session, "run it again").await;
    let second = until_tool_end(&mut events, "call-2").await;
    assert_eq!(permission_requests(&second), 0, "no approval asked again");
    let (is_error, result) = tool_end(&second);
    assert!(!is_error && result.contains("second"), "{result}");
    assert!(
        has(&rig.provider.last_tools(), "docs_tool"),
        "the servers did change"
    );
}

/// The live events up to and including the end of tool call `call_id`.
async fn until_tool_end(
    events: &mut tokio::sync::broadcast::Receiver<Arc<querymt_agent_core::events::EventEnvelope>>,
    call_id: &str,
) -> Vec<AgentEventKind> {
    let mut seen = Vec::new();
    loop {
        let envelope = tokio::time::timeout(Duration::from_secs(20), events.recv())
            .await
            .unwrap_or_else(|_| panic!("tool call {call_id} ended"))
            .expect("event stream open");
        let kind = envelope.kind().clone();
        let done = matches!(&kind, AgentEventKind::ToolCallEnd { tool_call_id, .. }
            if tool_call_id == call_id);
        seen.push(kind);
        if done {
            return seen;
        }
    }
}

fn permission_requests(events: &[AgentEventKind]) -> usize {
    events
        .iter()
        .filter(|kind| matches!(kind, AgentEventKind::PermissionRequested { .. }))
        .count()
}

/// `(is_error, result)` of the last `ToolCallEnd` in `events`.
fn tool_end(events: &[AgentEventKind]) -> (bool, String) {
    match events.last() {
        Some(AgentEventKind::ToolCallEnd {
            is_error, result, ..
        }) => (*is_error, result.clone()),
        other => panic!("not a tool call end: {other:?}"),
    }
}

/// No hook runs for a server change.
#[cfg(unix)]
#[tokio::test]
async fn no_hook_runs_for_a_server_change() {
    let log_dir = tempfile::tempdir().unwrap();
    let start = log_dir.path().join("start.log");
    let end = log_dir.path().join("end.log");
    let hook = |path: &Path| {
        serde_json::json!([{"hooks": [{
            "type": "command",
            "command": format!("cat >/dev/null; echo ran >> '{}'", path.display()),
            "timeout_sec": 10
        }]}])
    };
    let hooks = serde_json::json!({
        "enabled": true,
        "bypass_trust": true,
        "session_start": hook(&start),
        "session_end": hook(&end),
    });
    let rig = Rig::build(&[], |builder| {
        builder
            .with_hooks(crate::hooks::Hooks::new(serde_json::from_value(hooks).unwrap()).unwrap())
    })
    .await;
    let session = rig.new_session(vec![]).await;
    let runs = |path: &Path| {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .count()
    };
    assert_eq!(runs(&start), 1, "the hook runs when the session starts");

    rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect("resume");
    assert!(has(&rig.offered(&session).await, "docs_tool"), "added");
    rig.resume(&session, vec![]).await.expect("resume");
    assert!(!has(&rig.offered(&session).await, "docs_tool"), "removed");

    assert_eq!(runs(&start), 1, "no session start hook for a server change");
    assert_eq!(runs(&end), 0, "no session end hook for a server change");
}

/// Same list again: nothing is restarted.
#[cfg(unix)]
#[tokio::test]
async fn same_list_again() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await;
    let peer = rig
        .runtime(&session)
        .await
        .mcp_servers
        .peer("docs")
        .unwrap();

    rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect("resume");

    assert_eq!(pids(rig.dir(), "docs").len(), 1, "docs was not restarted");
    assert!(!peer.is_transport_closed());
    assert!(has(&rig.offered(&session).await, "docs_tool"));
}

/// Same list in another order: servers and environment variables.
#[cfg(unix)]
#[tokio::test]
async fn same_list_in_another_order() {
    let rig = Rig::new(&[]).await;
    let with_env = |name: &str, tool: &str, reversed: bool| {
        let McpServer::Stdio(server) = stdio(rig.dir(), name, tool) else {
            unreachable!()
        };
        let mut env = server.env.clone();
        env.push(EnvVariable::new("EXTRA", "1"));
        if reversed {
            env.reverse();
        }
        McpServer::Stdio(server.env(env))
    };
    let session = rig
        .new_session(vec![
            with_env("docs", "docs_tool", false),
            with_env("search", "search_tool", false),
        ])
        .await;

    rig.resume(
        &session,
        vec![
            with_env("search", "search_tool", true),
            with_env("docs", "docs_tool", true),
        ],
    )
    .await
    .expect("resume");

    assert_eq!(pids(rig.dir(), "docs").len(), 1);
    assert_eq!(pids(rig.dir(), "search").len(), 1);
}

/// Skipped server retried: the command is missing at first and installed
/// before the second resume.
#[cfg(unix)]
#[tokio::test]
async fn skipped_server_retried() {
    let rig = Rig::new(&[]).await;
    let command = rig.dir().join("docs-server");
    let docs = || {
        McpServer::Stdio(McpServerStdio::new("docs", command.clone()).env(stdio_env(
            rig.dir(),
            "docs",
            "docs_tool",
            "",
        )))
    };
    let session = rig.new_session(vec![docs()]).await;
    assert!(!has(&rig.offered(&session).await, "docs_tool"));
    assert_eq!(
        rig.runtime(&session)
            .await
            .mcp_tool_state
            .skipped_servers()
            .len(),
        1,
        "docs is skipped"
    );

    use std::os::unix::fs::PermissionsExt;
    std::fs::write(&command, format!("#!/bin/sh\n{STDIO_SERVER}")).unwrap();
    std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
    let response = rig.resume(&session, vec![docs()]).await.expect("resume");

    assert!(skipped(&response).is_empty());
    assert!(has(&rig.offered(&session).await, "docs_tool"));
}

/// Disconnected server reconnected: a new process is started.
#[cfg(unix)]
#[tokio::test]
async fn disconnected_server_reconnected() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await;
    let runtime = rig.runtime(&session).await;
    let first = pids(rig.dir(), "docs")[0];
    std::process::Command::new("kill")
        .arg(first.to_string())
        .status()
        .unwrap();
    eventually("the connection to end", || {
        runtime.mcp_servers.is_closed("docs") == Some(true)
    })
    .await;

    rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect("resume");

    let started = pids(rig.dir(), "docs");
    assert_eq!(started.len(), 2, "a new docs process was started");
    assert!(alive(started[1]));
    assert!(has(&rig.offered(&session).await, "docs_tool"));
}

/// Empty list keeps configured servers.
#[cfg(unix)]
#[tokio::test]
async fn empty_list_keeps_configured_servers() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(&[stdio(dir.path(), "linear", "linear_tool")]).await;
    let session = rig
        .new_session(vec![stdio(dir.path(), "docs", "docs_tool")])
        .await;
    let tools = rig.offered(&session).await;
    assert!(has(&tools, "linear_tool") && has(&tools, "docs_tool"));

    rig.resume(&session, vec![]).await.expect("resume");

    let tools = rig.offered(&session).await;
    assert!(has(&tools, "linear_tool") && !has(&tools, "docs_tool"));
}

/// Override removed: the agent-configured server of that name comes back.
#[tokio::test]
async fn override_removed() {
    let agent_docs = HttpFixture::start("agent_docs_tool").await;
    let client_docs = HttpFixture::start("client_docs_tool").await;
    let rig = Rig::new(&[agent_docs.server("docs", "agent")]).await;
    let session = rig
        .new_session(vec![client_docs.server("docs", "client")])
        .await;
    let tools = rig.offered(&session).await;
    assert!(has(&tools, "client_docs_tool") && !has(&tools, "agent_docs_tool"));

    rig.resume(&session, vec![]).await.expect("resume");

    let tools = rig.offered(&session).await;
    assert!(has(&tools, "agent_docs_tool") && !has(&tools, "client_docs_tool"));
}

/// Restoring the agent-provided server fails: the resume fails and the
/// session keeps the client-supplied `docs`.
#[cfg(unix)]
#[tokio::test]
async fn restoring_the_agent_provided_server_fails() {
    let agent_docs = HttpFixture::start("agent_docs_tool").await;
    let client_docs = HttpFixture::start("client_docs_tool").await;
    let rig = Rig::new(&[agent_docs.server("docs", "agent")]).await;
    let session = rig
        .new_session(vec![client_docs.server("docs", "client")])
        .await;
    agent_docs.down.store(true, Ordering::SeqCst);
    let peer = rig
        .runtime(&session)
        .await
        .mcp_servers
        .peer("docs")
        .unwrap();

    // The same resume also adds `notes`, which connects before it fails.
    let error = rig
        .resume(&session, vec![stdio(rig.dir(), "notes", "notes_tool")])
        .await
        .expect_err("fails");

    assert!(format!("{error:?}").contains("HTTP 503"), "{error:?}");
    let tools = rig.offered(&session).await;
    assert!(has(&tools, "client_docs_tool") && !has(&tools, "agent_docs_tool"));
    assert!(!has(&tools, "notes_tool"), "nothing was committed");
    assert!(!peer.is_transport_closed(), "the old connection was kept");
    assert_eq!(rig.runtime(&session).await.mcp_servers.client().len(), 1);
    let notes = pids(rig.dir(), "notes");
    assert_eq!(notes.len(), 1, "notes was started");
    eventually("the new notes process to end", || !alive(notes[0])).await;
}

/// Change during a turn: rejected, the turn goes on with its tools.
#[cfg(unix)]
#[tokio::test]
async fn change_during_a_turn() {
    let rig = Arc::new(Rig::new(&[]).await);
    let session = rig.new_session(vec![]).await;
    rig.provider.block_next.store(true, Ordering::SeqCst);
    let turn = {
        let (rig, session) = (rig.clone(), session.clone());
        tokio::spawn(async move { rig.prompt(&session, "slow turn").await })
    };
    rig.provider.started.notified().await;

    let error = rig
        .resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await
        .expect_err("rejected while a turn runs");
    assert!(
        format!("{error:?}").contains("can only change while the session is idle"),
        "{error:?}"
    );
    assert!(pids(rig.dir(), "docs").is_empty(), "nothing was connected");

    rig.provider.release.notify_one();
    turn.await.unwrap();
    assert!(!has(&rig.provider.last_tools(), "docs_tool"));
    assert!(rig.runtime(&session).await.mcp_servers.client().is_empty());
    // The same list is not a change, even during a turn.
    assert!(!has(&rig.offered(&session).await, "docs_tool"));
}

/// Prompt during a server change: it waits and is offered the new tools.
#[cfg(unix)]
#[tokio::test]
async fn prompt_during_a_server_change() {
    let rig = Arc::new(Rig::new(&[]).await);
    let session = rig.new_session(vec![]).await;
    let runtime = rig.runtime(&session).await;
    let change = {
        let (rig, session) = (rig.clone(), session.clone());
        tokio::spawn(async move {
            rig.resume(
                &session,
                vec![slow_stdio(rig.dir(), "docs", "docs_tool", "1")],
            )
            .await
        })
    };
    eventually("the change to hold the session", || {
        runtime.execution_permit.available_permits() == 0
    })
    .await;

    let prompt = {
        let (rig, session) = (rig.clone(), session.clone());
        tokio::spawn(async move { rig.prompt(&session, "during the change").await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        rig.provider.requests(),
        0,
        "the prompt waits for the change"
    );
    assert!(!change.is_finished());

    change.await.unwrap().expect("resume");
    prompt.await.unwrap();
    assert!(has(&rig.provider.last_tools(), "docs_tool"));
}

/// Second client replaces the list: one list per session, and client A (a
/// subscriber of the session's events, mapped as its connection does)
/// receives `querymt/session/toolsChanged`.
#[cfg(unix)]
#[tokio::test]
async fn second_client_replaces_the_list() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await;
    let mut client_a = rig.config.subscribe_events();

    rig.resume(&session, vec![stdio(rig.dir(), "search", "search_tool")])
        .await
        .expect("resume");

    let tools = rig.offered(&session).await;
    assert!(has(&tools, "search_tool") && !has(&tools, "docs_tool"));
    let notifications = tools_changed_for(&mut client_a, &session);
    assert!(!notifications.is_empty(), "client A is told");
    assert_eq!(notifications[0]["method"], "querymt/session/toolsChanged");
    assert_eq!(notifications[0]["params"]["session_id"], session.as_str());
}

/// Invalid server on resume: an HTTP server with an empty socket path.
#[cfg(unix)]
#[tokio::test]
async fn invalid_server_on_resume() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await;
    let mut meta = serde_json::Map::new();
    meta.insert("querymt".into(), serde_json::json!({ "socketPath": "" }));
    let invalid = McpServer::Http(McpServerHttp::new("broken", "http://localhost/mcp").meta(meta));

    let error = rig
        .resume(
            &session,
            vec![
                stdio(rig.dir(), "docs", "docs_tool"),
                stdio(rig.dir(), "search", "search_tool"),
                invalid,
            ],
        )
        .await
        .expect_err("rejected");

    assert!(format!("{error:?}").contains("broken"), "{error:?}");
    // Rejected before anything was connected.
    assert!(
        pids(rig.dir(), "search").is_empty(),
        "search was not started"
    );
    let tools = rig.offered(&session).await;
    assert!(has(&tools, "docs_tool") && !has(&tools, "search_tool"));
    assert_eq!(rig.runtime(&session).await.mcp_servers.client().len(), 1);
}

/// Duplicate names on resume of a running session.
#[cfg(unix)]
#[tokio::test]
async fn duplicate_names_on_resume_of_a_running_session() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await;

    let error = rig
        .resume(
            &session,
            vec![
                stdio(rig.dir(), "dup", "one"),
                stdio(rig.dir(), "dup", "two"),
            ],
        )
        .await
        .expect_err("rejected");

    assert_eq!(error.code, crate::acp::protocol::ErrorCode::INVALID_PARAMS);
    assert!(format!("{error:?}").contains("dup"), "{error:?}");
    assert!(pids(rig.dir(), "dup").is_empty());
    assert!(has(&rig.offered(&session).await, "docs_tool"));
}

// ── mcp-server-connection: resume responses ─────────────────────────────

/// Resume reports a failing added server.
#[cfg(unix)]
#[tokio::test]
async fn resume_reports_a_failing_added_server() {
    let rig = Rig::new(&[]).await;
    let session = rig.new_session(vec![]).await;
    let broken = McpServer::Stdio(McpServerStdio::new("broken", "false"));

    let response = rig
        .resume(
            &session,
            vec![broken, stdio(rig.dir(), "docs", "docs_tool")],
        )
        .await
        .expect("resume succeeds");

    assert_eq!(
        skipped(&response),
        vec![("broken".to_string(), "connect_failed".to_string())]
    );
    assert!(has(&rig.offered(&session).await, "docs_tool"));
}

/// Resume without a change still reports skipped servers: agent-configured
/// `linear` is skipped for a missing login.
#[tokio::test]
async fn resume_without_a_change_still_reports_skipped_servers() {
    let rig = Rig::new(&[]).await;
    let session = rig.new_session(vec![]).await;
    rig.runtime(&session)
        .await
        .mcp_tool_state
        .set_skipped_server(crate::agent::core::SkippedMcpServer::auth_required(
            "linear",
        ));

    let response = rig.resume(&session, vec![]).await.expect("resume");

    assert_eq!(
        skipped(&response),
        vec![("linear".to_string(), "auth_required".to_string())]
    );
    let clean = Rig::new(&[]).await;
    let session = clean.new_session(vec![]).await;
    assert!(skipped(&clean.resume(&session, vec![]).await.unwrap()).is_empty());
}

// ── session-mcp-servers: load ───────────────────────────────────────────

/// Reopen with an empty list: `session/load` of a running session keeps its
/// client-supplied servers.
#[cfg(unix)]
#[tokio::test]
async fn reopen_with_an_empty_list() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await;

    rig.handle
        .load_session(LoadSessionRequest::new(session.clone(), rig.dir()).mcp_servers(vec![]))
        .await
        .expect("load");

    assert!(has(&rig.offered(&session).await, "docs_tool"));
    assert_eq!(pids(rig.dir(), "docs").len(), 1);
}

/// Reload after the session was unloaded: the load starts it with the
/// request's servers.
#[cfg(unix)]
#[tokio::test]
async fn reload_after_the_session_was_unloaded() {
    let rig = Rig::new(&[]).await;
    let session = rig.new_session(vec![]).await;
    rig.handle
        .close_session(CloseSessionRequest::new(session.clone()))
        .await
        .expect("close");
    assert!(
        crate::agent::session_registry::live_session(&rig.handle.registry, &session)
            .await
            .is_none()
    );

    rig.handle
        .load_session(
            LoadSessionRequest::new(session.clone(), rig.dir()).mcp_servers(vec![stdio(
                rig.dir(),
                "docs",
                "docs_tool",
            )]),
        )
        .await
        .expect("load");

    assert!(has(&rig.offered(&session).await, "docs_tool"));
}

// ── querymt/session/tools lookup ────────────────────────────────────────

/// `querymt/session/tools` through the handle's extension entry point.
async fn tools_request(
    handle: &LocalAgentHandle,
    session: &str,
) -> Result<crate::control::tool_inventory::ToolInventoryResponse, Error> {
    let params = serde_json::json!({ "sessionId": session });
    let response = handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/session/tools",
            Arc::from(serde_json::value::RawValue::from_string(params.to_string()).unwrap()),
        ))
        .await?;
    Ok(serde_json::from_str(response.0.get()).expect("an inventory"))
}

mod access {
    use super::*;
    use crate::profile_host::{
        ProfileMetadata, ProfileRuntimeHost, ProfileRuntimeView, ProfileSource,
        SessionProfileBinding,
    };

    /// Session not loaded: a stored session that is not running is `-32002`
    /// and the request does not start it.
    #[cfg(unix)]
    #[tokio::test]
    async fn session_not_loaded() {
        let rig = Rig::new(&[]).await;
        let session = rig
            .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await;
        assert!(
            !rig.handle.unload_session_if_idle(&session).await.unwrap(),
            "the idle session is unloaded"
        );

        let error = tools_request(&rig.handle, &session)
            .await
            .expect_err("a session that is not running has no inventory");

        assert_eq!(i32::from(error.code), -32002);
        assert!(
            crate::agent::session_registry::live_session(&rig.handle.registry, &session)
                .await
                .is_none(),
            "the session stays unloaded"
        );
        assert_eq!(
            pids(rig.dir(), "docs").len(),
            1,
            "no server was started again"
        );
    }

    /// A profile host that has one runtime (`alpha`, run by `handle`) and
    /// binds every session to it. `builds` counts `runtime_for_profile`
    /// calls, which build a runtime in the real host.
    struct OneProfile {
        view: Arc<ProfileRuntimeView>,
        builds: Arc<std::sync::atomic::AtomicUsize>,
    }

    fn binding(view: &ProfileRuntimeView) -> SessionProfileBinding {
        view.metadata.session_binding()
    }

    #[async_trait]
    impl ProfileRuntimeHost for OneProfile {
        async fn list_profiles(&self) -> anyhow::Result<Vec<ProfileMetadata>> {
            Ok(vec![self.view.metadata.clone()])
        }
        async fn active_profile_id(&self) -> String {
            self.view.metadata.id.clone()
        }
        async fn set_active_profile(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn active_runtime(&self) -> anyhow::Result<Arc<ProfileRuntimeView>> {
            Ok(self.view.clone())
        }
        async fn runtime_for_profile(&self, _: &str) -> anyhow::Result<Arc<ProfileRuntimeView>> {
            self.builds
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.view.clone())
        }
        async fn bind_session_to_runtime(
            &self,
            _: &str,
            runtime: &ProfileRuntimeView,
        ) -> anyhow::Result<SessionProfileBinding> {
            Ok(binding(runtime))
        }
        async fn set_session_binding(
            &self,
            _: &str,
            _: SessionProfileBinding,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn session_binding(&self, _: &str) -> Option<SessionProfileBinding> {
            Some(binding(&self.view))
        }
        async fn adopt_unbound_session(
            &self,
            _: &str,
        ) -> anyhow::Result<Option<SessionProfileBinding>> {
            Ok(None)
        }
        async fn materialized_runtimes(&self) -> Vec<Arc<ProfileRuntimeView>> {
            vec![self.view.clone()]
        }
        async fn mcp_servers(&self) -> Vec<(String, McpServerConfig)> {
            Vec::new()
        }
        async fn workspace_profiles(&self) -> Vec<(String, crate::config::WorkspaceSettings)> {
            Vec::new()
        }
        #[cfg(feature = "remote")]
        fn set_mesh_handle(&self, _: crate::agent::remote::MeshHandle) {}
        #[cfg(feature = "remote")]
        async fn set_mesh(&self, _: crate::agent::remote::MeshHandle) {}
        async fn forget_session_binding(&self, _: &str) -> Option<SessionProfileBinding> {
            None
        }
        async fn shutdown(&self) {}
    }

    #[tokio::test]
    async fn standalone_effort_update_leaves_the_delegate_route_unchanged() {
        use crate::acp::protocol::ExtRequest;
        use crate::control::delegate_models::DELEGATE_ASSIGNMENT_CONFLICT_ACP_CODE;
        use crate::delegation::DelegateModelOverride;
        use crate::test_utils::delegation::{DelegateBehavior, TestHarness};
        use serde_json::{Value, json};

        async fn call(
            handle: &LocalAgentHandle,
            method: &str,
            params: Value,
        ) -> Result<Value, Error> {
            let response = handle
                .ext_method(ExtRequest::new(
                    method.to_owned(),
                    Arc::from(
                        serde_json::value::RawValue::from_string(params.to_string()).unwrap(),
                    ),
                ))
                .await?;
            Ok(serde_json::from_str(response.0.get()).unwrap())
        }

        let harness = TestHarness::new(vec![], DelegateBehavior::AlwaysOk).await;
        let handle = LocalAgentHandle::from_config(harness.config.clone());
        let runtime = harness.delegator.clone();
        let view = Arc::new(ProfileRuntimeView {
            metadata: ProfileMetadata {
                id: "alpha".into(),
                name: "alpha".into(),
                description: None,
                tags: vec![],
                source: ProfileSource::Embedded {
                    key: "alpha".into(),
                },
                config_kind: None,
                fingerprint: None,
            },
            handle: runtime,
            provider_lock: None,
        });
        handle.set_profiles(Arc::new(OneProfile {
            view,
            builds: Default::default(),
        }));
        let sid = &harness.env.session_id;
        let store = harness.config.provider.history_store();
        let stored = DelegateModelOverride {
            model_id: "missing/unadvertised".into(),
            node_id: Some("unadvertised-peer".into()),
        };
        store
            .set_delegate_assignment(sid, "agent1", Some(stored.clone()), Some(0))
            .await
            .unwrap();
        let read = "querymt/session/delegateModels";
        let write = "querymt/session/setDelegateModel";
        let capabilities = call(&handle, "querymt/capabilities", json!({}))
            .await
            .unwrap();
        assert_eq!(capabilities["strict_model_routing_version"], 1);
        let mut revision = call(&handle, read, json!({"sessionId": sid}))
            .await
            .unwrap()["revision"]
            .as_u64()
            .unwrap();
        for (agent, effort, expected_model) in [
            ("agent1", json!("high"), json!(stored)),
            ("agent2", json!("auto"), Value::Null),
            ("agent1", Value::Null, json!(stored)),
        ] {
            let ack = call(&handle, write, json!({
                "sessionId": sid, "agentId": agent, "reasoningEffort": effort, "expectedRevision": revision,
            })).await.unwrap();
            assert_eq!(ack["revision"], revision + 1);
            revision += 1;
            let state = call(&handle, read, json!({"sessionId": sid}))
                .await
                .unwrap();
            assert_eq!(state["revision"], revision);
            let assignment = state["assignments"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["agent_id"] == agent)
                .unwrap();
            assert_eq!(assignment["model"], expected_model);
            assert_eq!(assignment["reasoning_effort"], effort);
        }
        let error = call(&handle, write, json!({
            "sessionId": sid, "agentId": "agent1", "reasoningEffort": "low", "expectedRevision": revision - 1,
        })).await.unwrap_err();
        assert_eq!(i32::from(error.code), DELEGATE_ASSIGNMENT_CONFLICT_ACP_CODE);
        for invalid in [
            json!({"sessionId": sid, "agentId": "agent1", "reasoningEffort": "high"}),
            json!({"sessionId": sid, "agentId": "agent1", "expectedRevision": revision}),
            json!({"sessionId": sid, "agentId": "agent1", "expectedRevision": revision, "reasoningEffort": "high", "nodeId": "local"}),
        ] {
            assert_eq!(
                i32::from(call(&handle, write, invalid).await.unwrap_err().code),
                -32602
            );
        }
        assert_eq!(
            call(&handle, read, json!({"sessionId": sid}))
                .await
                .unwrap()["revision"],
            revision
        );
    }

    /// Session of a profile: the session runs in the profile's runtime, not in
    /// the connection's own registry. The lookup only observes built runtimes
    /// and never asks the host for one (which would build it).
    #[cfg(unix)]
    #[tokio::test]
    async fn session_of_a_profile() {
        let connection = Rig::new(&[]).await;
        let profile = Rig::new(&[]).await;
        let view = Arc::new(ProfileRuntimeView {
            metadata: ProfileMetadata {
                id: "alpha".into(),
                name: "alpha".into(),
                description: None,
                tags: Vec::new(),
                source: ProfileSource::Embedded {
                    key: "alpha".into(),
                },
                config_kind: None,
                fingerprint: None,
            },
            handle: profile.handle.clone(),
            provider_lock: None,
        });
        let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let host: crate::agent::handle::ProfileRuntime = Arc::new(OneProfile {
            view,
            builds: builds.clone(),
        });
        connection.handle.profiles.store(Arc::new(Some(host)));
        let session = profile
            .new_session(vec![stdio(profile.dir(), "docs", "docs_tool")])
            .await;
        assert!(
            crate::agent::session_registry::live_session(&connection.handle.registry, &session)
                .await
                .is_none(),
            "the connection does not run the session itself"
        );

        let listed = tools_request(&connection.handle, &session)
            .await
            .expect("the inventory of the profile's session");

        assert!(listed.tools.iter().any(|tool| tool.name == "docs_tool"));
        assert!(listed.servers.iter().any(|server| server.name == "docs"));
        assert_eq!(
            builds.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "no profile runtime was built"
        );
    }
}

// ── toolsChanged ────────────────────────────────────────────────────────

mod tools_changed {
    use super::*;

    /// Server tool list changed during a session: the server announces a new
    /// tool while the session is idle; clients hear of it without a prompt.
    #[cfg(unix)]
    #[tokio::test]
    async fn server_tool_list_changed_during_a_session() {
        let rig = Rig::new(&[]).await;
        let trigger = rig.dir().join("trigger");
        let tool_file = rig.dir().join("tool");
        std::fs::write(&tool_file, "new_tool").unwrap();
        let mut env = stdio_env(rig.dir(), "docs", "old_tool", "");
        env.push(EnvVariable::new("TRIGGER", trigger.display().to_string()));
        env.push(EnvVariable::new(
            "TOOL_FILE",
            tool_file.display().to_string(),
        ));
        let docs = McpServer::Stdio(
            McpServerStdio::new("docs", "sh")
                .args(vec!["-c".to_string(), ANNOUNCING_SERVER.to_string()])
                .env(env),
        );
        let session = rig.new_session(vec![docs]).await;
        let mut client = rig.config.subscribe_events();
        let runtime = rig.runtime(&session).await;
        assert!(runtime.mcp_tool_state.load().tools.contains_key("old_tool"));

        std::fs::write(&trigger, "").unwrap();

        next_tools_changed(&mut client, &session).await;
        assert_eq!(rig.provider.requests(), 0, "no prompt was sent");
        let tools = runtime.mcp_tool_state.load();
        assert!(tools.tools.contains_key("new_tool") && !tools.tools.contains_key("old_tool"));
    }

    /// Servers replaced through resume.
    #[cfg(unix)]
    #[tokio::test]
    async fn servers_replaced_through_resume() {
        let rig = Rig::new(&[]).await;
        let session = rig.new_session(vec![]).await;
        let mut client = rig.config.subscribe_events();

        rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await
            .expect("resume");

        let notifications = tools_changed_for(&mut client, &session);
        assert_eq!(notifications.len(), 1, "{notifications:?}");
        assert_eq!(notifications[0]["method"], "querymt/session/toolsChanged");
        assert_eq!(notifications[0]["params"]["session_id"], session.as_str());
    }

    /// Resume without a server change: nothing is reconnected, nothing is sent.
    #[cfg(unix)]
    #[tokio::test]
    async fn resume_without_a_server_change() {
        let rig = Rig::new(&[]).await;
        let session = rig
            .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await;
        let mut client = rig.config.subscribe_events();

        rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await
            .expect("resume");

        assert_eq!(pids(rig.dir(), "docs").len(), 1, "nothing was reconnected");
        assert!(tools_changed_for(&mut client, &session).is_empty());
    }

    /// Tool settings changed between turns: the deny list changes so the
    /// second turn offers fewer tools.
    #[tokio::test]
    async fn tool_settings_changed_between_turns() {
        let rig = Rig::new(&[]).await;
        let session = rig.new_session(vec![]).await;
        let mut client = rig.config.subscribe_events();
        rig.prompt(&session, "first").await;
        assert!(
            tools_changed_for(&mut client, &session).is_empty(),
            "the first turn has no previous set"
        );
        #[cfg(feature = "remote")]
        let SessionActorRef::Local(actor) = rig.session_ref(&session).await else {
            panic!("a local session");
        };
        #[cfg(not(feature = "remote"))]
        let SessionActorRef::Local(actor) = rig.session_ref(&session).await;
        actor
            .ask(crate::agent::messages::SetDeniedTools {
                tools: vec!["shell".parse().unwrap()],
            })
            .await
            .expect("set the deny list");

        rig.prompt(&session, "second").await;

        assert_eq!(tools_changed_for(&mut client, &session).len(), 1);
        assert!(!has(&rig.provider.last_tools(), "shell"));
    }

    /// No change, no notification: two consecutive turns offer the same tools.
    #[cfg(unix)]
    #[tokio::test]
    async fn no_change_no_notification() {
        let rig = Rig::new(&[]).await;
        let session = rig
            .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await;
        let mut client = rig.config.subscribe_events();

        rig.prompt(&session, "first").await;
        rig.prompt(&session, "second").await;

        assert!(tools_changed_for(&mut client, &session).is_empty());
    }
}

// ── Sessions hosted on another node (design D4) ─────────────────────────

#[cfg(feature = "remote")]
mod remote_hosted {
    use super::*;
    use crate::agent::remote::RemoteNodeManager;
    use crate::agent::remote::scope::{MeshScopeId, scoped_node_manager_for_peer};
    use kameo::actor::Spawn;

    /// A viewer attached to a session another node (a second handle on the
    /// shared test mesh) owns, so that the viewer holds its bookmark.
    /// Returns the viewer, the owner and the session id.
    async fn attached_remote_session() -> (Rig, Rig, String) {
        let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
        let viewer = Rig::new(&[]).await;
        viewer.handle.set_mesh(mesh.clone());
        let owner = Rig::new(&[]).await;

        let peer_id = *mesh.peer_id();
        let manager = RemoteNodeManager::spawn(
            RemoteNodeManager::new(
                owner.config.clone(),
                owner.handle.registry.clone(),
                Some(mesh.clone()),
                owner.handle.scheduler_handle.clone(),
            )
            .with_profiles_slot(owner.handle.profiles.clone())
            .with_node_name("owner".to_string()),
        );
        crate::agent::remote::test_helpers::fixtures::route_node_manager(mesh, &manager);
        mesh.register_actor(
            manager.clone(),
            scoped_node_manager_for_peer(&MeshScopeId::lan_default(), &peer_id),
        )
        .await;
        let created = manager
            .ask(crate::agent::remote::CreateRemoteSession { cwd: None })
            .await
            .expect("create the owner's session");

        let params = serde_json::json!({
            "node_id": peer_id.to_string(),
            "session_id": created.session_id,
        });
        viewer
            .handle
            .ext_method(crate::acp::protocol::ExtRequest::new(
                "querymt/remote/attachSession",
                Arc::from(serde_json::value::RawValue::from_string(params.to_string()).unwrap()),
            ))
            .await
            .expect("attach the remote session");
        (viewer, owner, created.session_id)
    }

    /// Remote-hosted session: the resume succeeds, the session keeps running
    /// on its node without `docs`, and `docs` is reported as unsupported.
    #[cfg(unix)]
    #[tokio::test]
    async fn remote_hosted_session() {
        let (viewer, owner, session) = attached_remote_session().await;

        let response = viewer
            .resume(&session, vec![stdio(viewer.dir(), "docs", "docs_tool")])
            .await
            .expect("the resume of a remote-hosted session succeeds");

        assert_eq!(
            skipped(&response),
            vec![("docs".to_string(), "unsupported_remote".to_string())]
        );
        let error = skipped_error(&response);
        assert!(error.contains("another node"), "{error}");
        assert!(
            pids(viewer.dir(), "docs").is_empty(),
            "docs was not started"
        );
        assert!(
            viewer
                .config
                .provider
                .history_store()
                .get_session(&session)
                .await
                .unwrap()
                .is_none(),
            "the session was not started locally"
        );
        let owned = crate::agent::session_registry::live_session(&owner.handle.registry, &session)
            .await
            .expect("the session runs on its node");
        let runtime = owned.runtime().await.expect("owner runtime");
        assert!(runtime.mcp_servers.client().is_empty());
        assert!(runtime.mcp_tool_state.load().servers.is_empty());
    }

    /// Remote-hosted session without servers: nothing is reported.
    #[cfg(unix)]
    #[tokio::test]
    async fn remote_hosted_session_without_servers() {
        let (viewer, _owner, session) = attached_remote_session().await;

        let response = viewer
            .resume(&session, vec![])
            .await
            .expect("the resume of a remote-hosted session succeeds");

        assert!(skipped(&response).is_empty());
    }

    /// Session hosted on another node: `-32002`, and the viewer starts nothing.
    #[cfg(unix)]
    #[tokio::test]
    async fn session_hosted_on_another_node() {
        let (viewer, _owner, session) = attached_remote_session().await;

        let error = tools_request(&viewer.handle, &session)
            .await
            .expect_err("the tools of a remote session cannot be read");

        assert_eq!(i32::from(error.code), -32002);
        assert!(
            format!("{error:?}").contains("another node"),
            "the error says why: {error:?}"
        );
        assert!(
            viewer
                .config
                .provider
                .history_store()
                .get_session(&session)
                .await
                .unwrap()
                .is_none(),
            "the session was not started locally"
        );
    }
}

/// The error text of the first reported skipped server.
#[cfg(feature = "remote")]
fn skipped_error(response: &ResumeSessionResponse) -> String {
    response.meta.as_ref().unwrap()["querymt"]["skippedMcpServers"][0]["error"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

// ── session-tool-inventory scenarios ────────────────────────────────────

mod inventory {
    use super::*;
    use crate::control::tool_inventory::{
        ServerOrigin, ServerStatus, ToolInventoryResponse, ToolSource,
    };
    use querymt_agent_core::events::SkippedMcpKind;

    async fn inventory(rig: &Rig, session: &str) -> ToolInventoryResponse {
        rig.session_ref(session)
            .await
            .tool_inventory()
            .await
            .expect("inventory")
    }

    fn server<'a>(
        inventory: &'a ToolInventoryResponse,
        name: &str,
    ) -> &'a crate::control::tool_inventory::InventoryServer {
        inventory
            .servers
            .iter()
            .find(|server| server.name == name)
            .unwrap_or_else(|| panic!("server `{name}` is listed"))
    }

    /// Inventory matches the next turn: the names the inventory lists are
    /// the `tools` of the next model request.
    #[cfg(unix)]
    #[tokio::test]
    async fn inventory_matches_the_next_turn() {
        let rig = Rig::new(&[]).await;
        let session = rig
            .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await;

        let listed = inventory(&rig, &session).await;
        let mut names: Vec<_> = listed.tools.iter().map(|tool| tool.name.clone()).collect();
        names.sort();
        let offered = rig.offered(&session).await;

        assert_eq!(names, offered);
        assert!(has(&names, "docs_tool") && has(&names, "shell"));
        let docs_tool = listed
            .tools
            .iter()
            .find(|tool| tool.name == "docs_tool")
            .unwrap();
        assert_eq!(docs_tool.source, ToolSource::mcp("docs"));
        assert_eq!(docs_tool.description, "fixture");
    }

    /// D14: an agent whose `tools` list has no MCP entries still offers the
    /// tools of a server a client attaches, until it is detached; the
    /// inventory agrees with the model request. `strict_tools` opts out.
    #[cfg(unix)]
    #[tokio::test]
    async fn attached_server_with_an_allow_list() {
        use crate::agent::core::ToolPolicy;
        let restricted = |strict: bool| {
            move |builder: AgentConfigBuilder| {
                builder
                    .with_tool_policy(ToolPolicy::BuiltInOnly)
                    .with_allowed_tools(["read_tool".parse().unwrap()])
                    .with_strict_mcp_tools(strict)
            }
        };

        let rig = Rig::build(&[], restricted(false)).await;
        let session = rig.new_session(vec![]).await;
        assert!(!has(&rig.offered(&session).await, "docs_tool"));

        rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await
            .expect("attach");
        let offered = rig.offered(&session).await;
        assert!(has(&offered, "docs_tool") && has(&offered, "read_tool"));
        assert!(
            !has(&offered, "shell"),
            "the allow list still limits built-ins"
        );
        let listed = inventory(&rig, &session).await;
        let mut names: Vec<_> = listed.tools.iter().map(|tool| tool.name.clone()).collect();
        names.sort();
        assert_eq!(names, offered);

        rig.resume(&session, vec![]).await.expect("detach");
        assert!(!has(&rig.offered(&session).await, "docs_tool"));

        let strict = Rig::build(&[], restricted(true)).await;
        let session = strict
            .new_session(vec![stdio(strict.dir(), "docs", "docs_tool")])
            .await;
        assert!(!has(&strict.offered(&session).await, "docs_tool"));
    }

    /// A call runs the tool offered for its name, on the source that claimed
    /// it: a source the policy excludes claims no name and runs nothing.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_call_runs_the_offered_tool() {
        use crate::agent::core::ToolPolicy;
        /// `(is_error, text)` of the stored result of a call of `tool` in a
        /// new turn (a call rejected before it runs emits no tool events).
        async fn call(rig: &Rig, session: &str, id: &str, tool: &str) -> (bool, String) {
            use querymt_agent_core::model::MessagePart;
            rig.provider.call_next(id, tool, serde_json::json!({}));
            rig.prompt(session, "call it").await;
            let history = rig
                .config
                .provider
                .history_store()
                .get_history(session)
                .await
                .unwrap();
            history
                .iter()
                .flat_map(|message| message.parts.iter())
                .find_map(|part| match part {
                    MessagePart::ToolResult {
                        call_id,
                        is_error,
                        content,
                        ..
                    } if call_id == id => Some((
                        *is_error,
                        content
                            .iter()
                            .filter_map(|part| match part {
                                querymt::chat::ToolResultPart::Text { text } => Some(text.as_str()),
                                _ => None,
                            })
                            .collect(),
                    )),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("a result of {id} is stored"))
        }

        // Built-in tools only: the agent's `fs` is excluded, the attached
        // `docs` is not, and both provide `search`.
        let dir = tempfile::tempdir().unwrap();
        let rig = Rig::build(
            &[
                stdio(dir.path(), "fs", "search"),
                stdio(dir.path(), "wiki", "wiki_tool"),
            ],
            |builder| builder.with_tool_policy(ToolPolicy::BuiltInOnly),
        )
        .await;
        let session = rig
            .new_session(vec![stdio(dir.path(), "docs", "search")])
            .await;
        let offered = rig.offered(&session).await;
        assert!(has(&offered, "search") && !has(&offered, "wiki_tool"));
        let (is_error, result) = call(&rig, &session, "c1", "search").await;
        assert!(!is_error && result.contains("ran on docs"), "{result}");
        let (is_error, result) = call(&rig, &session, "c2", "wiki_tool").await;
        assert!(is_error && result.contains("not available"), "{result}");

        // Provider tools only: the built-in `read_tool` claims no name, so the
        // attached server's `read_tool` is offered and runs.
        let rig = Rig::build(&[], |builder| {
            builder.with_tool_policy(ToolPolicy::ProviderOnly)
        })
        .await;
        let session = rig
            .new_session(vec![stdio(rig.dir(), "docs", "read_tool")])
            .await;
        let (is_error, result) = call(&rig, &session, "c3", "read_tool").await;
        assert!(!is_error && result.contains("ran on docs"), "{result}");

        // An MCP tool named like the built-in `question` is scheduled as what
        // it is: its result is no clarification answer.
        let session = rig
            .new_session(vec![stdio(rig.dir(), "ask", "question")])
            .await;
        let (is_error, result) = call(&rig, &session, "c4", "question").await;
        assert!(!is_error && result.contains("ran on ask"), "{result}");
        let intents = rig
            .config
            .provider
            .history_store()
            .list_intent_snapshots(&session)
            .await
            .unwrap();
        assert!(
            intents
                .iter()
                .all(|intent| intent.source != "clarification_answer"),
            "{intents:?}"
        );
    }

    /// Connected and skipped servers: an agent-provided server, a connected
    /// client server, a client server that failed to start and an agent
    /// server that needs a login.
    #[cfg(unix)]
    #[tokio::test]
    async fn connected_and_skipped_servers() {
        let dir = tempfile::tempdir().unwrap();
        let rig = Rig::new(&[
            stdio(dir.path(), "fs", "fs_tool"),
            stdio(dir.path(), "linear", "linear_tool"),
        ])
        .await;
        let broken = McpServer::Stdio(McpServerStdio::new("broken", "/nonexistent/qmt-command"));
        let session = rig
            .new_session(vec![stdio(dir.path(), "docs", "docs_tool"), broken])
            .await;
        // `linear` needs a login: the session left it out.
        let runtime = rig.runtime(&session).await;
        runtime.mcp_tool_state.remove_server("linear");
        runtime.mcp_tool_state.set_skipped_server(
            crate::control::notifications::SkippedMcpServer::auth_required("linear"),
        );

        let listed = inventory(&rig, &session).await;

        let names: Vec<_> = listed.servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["fs", "linear", "docs", "broken"], "session order");
        let fs = server(&listed, "fs");
        assert_eq!(
            (fs.origin, fs.status, fs.tool_count),
            (ServerOrigin::Agent, ServerStatus::Connected, 1)
        );
        let linear = server(&listed, "linear");
        assert_eq!(
            (linear.origin, linear.status, linear.skip_kind),
            (
                ServerOrigin::Agent,
                ServerStatus::Skipped,
                Some(SkippedMcpKind::AuthRequired)
            )
        );
        assert_eq!(linear.tool_count, 0);
        let docs = server(&listed, "docs");
        assert_eq!(
            (docs.origin, docs.status, docs.tool_count),
            (ServerOrigin::Client, ServerStatus::Connected, 1)
        );
        let broken = server(&listed, "broken");
        assert_eq!(
            (broken.origin, broken.status, broken.skip_kind),
            (
                ServerOrigin::Client,
                ServerStatus::Skipped,
                Some(SkippedMcpKind::ConnectFailed)
            )
        );
        assert!(broken.error.is_some());
    }

    /// Disconnected server: the process of a connected stdio server exits.
    #[cfg(unix)]
    #[tokio::test]
    async fn disconnected_server() {
        let rig = Rig::new(&[]).await;
        let session = rig
            .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await;
        let runtime = rig.runtime(&session).await;
        assert_eq!(
            server(&inventory(&rig, &session).await, "docs").status,
            ServerStatus::Connected
        );
        std::process::Command::new("kill")
            .arg(pids(rig.dir(), "docs")[0].to_string())
            .status()
            .unwrap();
        eventually("the connection to end", || {
            runtime.mcp_servers.is_closed("docs") == Some(true)
        })
        .await;

        let listed = inventory(&rig, &session).await;

        assert_eq!(server(&listed, "docs").status, ServerStatus::Disconnected);
    }

    /// Secrets are not reported: an argument and an environment value of a
    /// client-supplied stdio server.
    #[cfg(unix)]
    #[tokio::test]
    async fn secrets_are_not_reported() {
        let rig = Rig::new(&[]).await;
        let mut env = stdio_env(rig.dir(), "docs", "docs_tool", "");
        env.push(EnvVariable::new("API_KEY", "secret123"));
        let docs = McpServer::Stdio(
            McpServerStdio::new("docs", "sh")
                .args(vec![
                    "-c".to_string(),
                    STDIO_SERVER.to_string(),
                    "docs".to_string(),
                    "--token=abc123".to_string(),
                ])
                .env(env),
        );
        let session = rig.new_session(vec![docs]).await;

        let listed = inventory(&rig, &session).await;

        assert_eq!(server(&listed, "docs").status, ServerStatus::Connected);
        let wire = serde_json::to_string(&listed).unwrap();
        assert!(
            !wire.contains("abc123") && !wire.contains("secret123"),
            "{wire}"
        );
    }
}
