//! Replacing the client-supplied MCP servers of a running session through
//! `session/resume` (spec `session-mcp-servers`, design D1), driven through
//! the handle with a recording mock provider, real stdio MCP server
//! processes (a small shell script) and an HTTP MCP server fixture.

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
    let permission = loop {
        let pending = rig.config.pending_elicitations.lock().await;
        if let Some(id) = pending.keys().next() {
            break id.clone();
        }
        drop(pending);
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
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

/// Second client replaces the list: one list per session. (The
/// `querymt/session/toolsChanged` notification to the first client belongs
/// to task 4.4.)
#[tokio::test]
async fn second_client_replaces_the_list() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await;

    rig.resume(&session, vec![stdio(rig.dir(), "search", "search_tool")])
        .await
        .expect("resume");

    let tools = rig.offered(&session).await;
    assert!(has(&tools, "search_tool") && !has(&tools, "docs_tool"));
}

/// Invalid server on resume: an HTTP server with an empty socket path.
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
    #[tokio::test]
    async fn remote_hosted_session_without_servers() {
        let (viewer, _owner, session) = attached_remote_session().await;

        let response = viewer
            .resume(&session, vec![])
            .await
            .expect("the resume of a remote-hosted session succeeds");

        assert!(skipped(&response).is_empty());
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
