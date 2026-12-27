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
