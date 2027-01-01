//! The rig of the history-consistency tests: a scripted provider that compares
//! what a run sends with what a reload of the session would send, and the `Run`
//! and `Setup` that drive it. Moved here from `agent/history_consistency_tests.rs`
//! in task 9.2 (verbatim, visibility `pub`): the tests that stay and the one that
//! moved to `acp/history_replay_tests.rs` use one definition. Task 9.5 merges the
//! copy that the mode tests take to `querymt-agent-middleware` with this rig.

use crate::agent::core::McpToolState;
use crate::extension::scripted_stage_tests::Stages;
use crate::middleware::Middleware;
use crate::session::provider::SessionProvider;
use crate::test_utils::UndoTestFixture;
use crate::tools::{Tool as _, builtins::WriteFileTool};
use async_trait::async_trait;
use querymt::chat::{ChatCall, ChatCapabilities, ChatMessage, ChatOutput, FinishReason, Tool};
use querymt::error::LLMError;
use querymt::plugin::{Fut, LLMProviderFactory};
use querymt::{LLMProvider, Usage};
use querymt_agent_core::projection::{RequestTarget, project_request};
use querymt_agent_core::session::backend::StorageBackend;
use std::sync::{Arc, Mutex, OnceLock};

/// What the scripted provider answers request number `index` with.
pub type Script = dyn Fn(usize) -> ChatOutput + Send + Sync;

/// Runs inside the provider while it answers a request, before the reply is
/// returned.
pub type Hook = Arc<dyn Fn() -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// One request as the provider received it.
#[derive(Clone)]
pub struct Seen {
    pub messages: Vec<ChatMessage>,
    /// The names of the tools the request offered.
    pub tools: Vec<String>,
}

pub struct Inner {
    pub script: Box<Script>,
    pub tools: Vec<Tool>,
    /// What the provider declares (the model profile of the provider it
    /// stands for).
    pub capabilities: ChatCapabilities,
    pub seen: Mutex<Vec<Seen>>,
    /// Differences found between a request and a reload, one line each.
    pub divergences: Mutex<Vec<String>>,
    /// The store to reload from and the session to reload.
    pub reload: OnceLock<(Arc<SessionProvider>, String)>,
    /// A hook to run while answering request number `.0`.
    pub before_reply: OnceLock<(usize, Hook)>,
    /// What the provider says it stamps on its output (`None`: it does not
    /// say). Read when a run resolves its model, so a change applies from the
    /// next run.
    pub provenance: Mutex<Option<querymt::chat::ChatOutputProvenance>>,
}

/// A provider that answers from a script and checks every request against a
/// reload of the session.
#[derive(Clone)]
pub struct ScriptedProvider(pub Arc<Inner>);

impl ScriptedProvider {
    pub fn new(
        tool_updates: bool,
        script: impl Fn(usize) -> ChatOutput + Send + Sync + 'static,
    ) -> Self {
        Self::with_capabilities(
            ChatCapabilities::NONE.with_tool_updates(tool_updates),
            script,
        )
    }

    pub fn with_capabilities(
        capabilities: ChatCapabilities,
        script: impl Fn(usize) -> ChatOutput + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(Inner {
            script: Box::new(script),
            tools: vec![WriteFileTool::new().definition()],
            capabilities,
            seen: Mutex::default(),
            divergences: Mutex::default(),
            reload: OnceLock::new(),
            before_reply: OnceLock::new(),
            provenance: Mutex::new(None),
        }))
    }

    /// A provider that states the provenance it stamps, as OpenAI, xAI and
    /// Codex do.
    pub fn stating(self, endpoint: &str) -> Self {
        self.state_endpoint(endpoint);
        self
    }

    /// Point the provider at another endpoint: its next run's model states it.
    pub fn state_endpoint(&self, endpoint: &str) {
        *self.0.provenance.lock().unwrap() = Some(querymt::chat::ChatOutputProvenance {
            provider: "mock".into(),
            protocol: "responses".into(),
            model: "mock-model".into(),
            endpoint: endpoint.into(),
        });
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.0.seen.lock().unwrap().clone()
    }

    pub fn divergences(&self) -> Vec<String> {
        self.0.divergences.lock().unwrap().clone()
    }

    /// Compare `call` with the request a fresh load of the session prepares.
    pub async fn compare_with_reload(&self, index: usize, call: &ChatCall<'_>) {
        let Some((provider, session)) = self.0.reload.get() else {
            return;
        };
        let handle = provider.with_session(session).await.expect("session loads");
        let stored = handle
            .get_effective_agent_history()
            .await
            .expect("history loads");
        // A later run resolves its model first and takes the identity from it.
        // A later run resolves its model first and takes the identity from it.
        let model = handle.resolve_model().await.expect("model resolves");
        let target = handle.output_target(&model, &stored);
        let projected = project_request(
            &stored,
            &RequestTarget {
                audio: self.0.capabilities.audio_input,
                output: target.as_ref(),
                max_prompt_bytes: handle
                    .execution_config()
                    .and_then(|config| config.max_prompt_bytes),
                tool_changes: self.0.capabilities.tool_updates,
            },
        )
        .expect("history projects");
        let (expected_tools, expected) = (projected.baseline_tools, projected.messages);

        let sent = durable(call.messages);
        let reloaded = durable(&expected);
        if let Some(difference) = first_difference(&sent, &reloaded) {
            self.0
                .divergences
                .lock()
                .unwrap()
                .push(format!("request {index}: messages: {difference}"));
        }
        if self.0.capabilities.tool_updates {
            let sent_tools = serde_json::to_value(call.tools).unwrap();
            let reloaded_tools = serde_json::to_value(expected_tools).unwrap();
            if sent_tools != reloaded_tools {
                self.0.divergences.lock().unwrap().push(format!(
                    "request {index}: tools: sent {sent_tools}, reload {reloaded_tools}"
                ));
            }
        }
    }
}

/// The messages as JSON, without cache hints.
pub fn durable(messages: &[ChatMessage]) -> Vec<serde_json::Value> {
    messages
        .iter()
        .map(|message| {
            let mut message = message.clone();
            message.cache = None;
            serde_json::to_value(message).unwrap()
        })
        .collect()
}

pub fn first_difference(
    sent: &[serde_json::Value],
    reloaded: &[serde_json::Value],
) -> Option<String> {
    let at = sent.iter().zip(reloaded).position(|(a, b)| a != b);
    match at {
        Some(i) => Some(format!(
            "first difference at message {i}: sent {}, reload {}",
            sent[i], reloaded[i]
        )),
        None if sent.len() != reloaded.len() => Some(format!(
            "sent {} messages, reload {}; the first message only one side has is {}",
            sent.len(),
            reloaded.len(),
            sent.get(reloaded.len())
                .or_else(|| reloaded.get(sent.len()))
                .map_or_else(String::new, ToString::to_string)
        )),
        None => None,
    }
}

#[async_trait]
impl querymt::chat::ChatProvider for ScriptedProvider {
    fn capabilities(&self) -> ChatCapabilities {
        self.0.capabilities
    }

    fn output_provenance(&self) -> Option<querymt::chat::ChatOutputProvenance> {
        self.0.provenance.lock().unwrap().clone()
    }

    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        let index = {
            let mut seen = self.0.seen.lock().unwrap();
            seen.push(Seen {
                messages: call.messages.to_vec(),
                tools: call
                    .tools
                    .map(|tools| {
                        tools
                            .iter()
                            .map(|tool| tool.function.name.clone())
                            .collect()
                    })
                    .unwrap_or_default(),
            });
            seen.len() - 1
        };
        self.compare_with_reload(index, call).await;
        if let Some((at, hook)) = self.0.before_reply.get()
            && *at == index
        {
            hook().await;
        }
        Ok((self.0.script)(index))
    }
}

#[async_trait]
impl querymt::completion::CompletionProvider for ScriptedProvider {
    async fn complete(
        &self,
        _: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, LLMError> {
        Err(LLMError::NotImplemented("scripted".into()))
    }
}

#[async_trait]
impl querymt::embedding::EmbeddingProvider for ScriptedProvider {
    async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        Err(LLMError::NotImplemented("scripted".into()))
    }
}

impl LLMProvider for ScriptedProvider {
    fn tools(&self) -> Option<&[Tool]> {
        Some(&self.0.tools)
    }
}

pub struct ScriptedFactory(ScriptedProvider);

impl LLMProviderFactory for ScriptedFactory {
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

// ---- scripted replies ----

pub fn usage(input_tokens: u32) -> Usage {
    Usage {
        input_tokens,
        output_tokens: 5,
        ..Usage::default()
    }
}

pub fn done(used: u32) -> ChatOutput {
    done_saying("done", used)
}

pub fn done_saying(text: &str, used: u32) -> ChatOutput {
    ChatOutput::from_projections(
        None,
        Some(text.into()),
        None,
        Some(usage(used)),
        Some(FinishReason::Stop),
    )
}

// ---- the run ----

pub struct Run {
    pub fixture: UndoTestFixture,
    pub provider: ScriptedProvider,
    pub session: String,
    /// Keeps the repository-knowledge cache alive for the run.
    pub _knowledge_cache: Option<tempfile::TempDir>,
}

#[derive(Default)]
pub struct Setup {
    pub stages: Option<Stages>,
    pub middleware: Vec<Arc<dyn Middleware>>,
    pub mcp: Option<Arc<McpToolState>>,
    /// Test seam: the context window the loop checks each prepared request
    /// against (`KernelContext::context_window_override`). `None`: the model
    /// catalog's, which has no entry for the mock model, so no request is
    /// ever over it.
    pub context_window: Option<u32>,
    /// Turn repository knowledge delivery on for the session's checkout,
    /// which holds the files of [`write_repository`].
    pub repository: Option<crate::config::RepositoryKnowledgeSettings>,
}

/// A repository for repository knowledge: a checkout with a source file, the
/// architecture notes and a knowledge configuration.
pub fn write_repository(root: &std::path::Path) {
    std::fs::create_dir_all(root.join(".git")).unwrap();
    for (path, body) in [
        (
            ".qmt/knowledge.toml",
            "version = 1\n[documents]\ninclude = [\"docs/**/*.md\", \"src/**/AGENTS.md\"]\n[code]\ninclude = [\"src/**/*.rs\"]\n",
        ),
        ("src/queue.rs", "pub fn push_task() {}\n"),
        (
            "src/AGENTS.md",
            "# Source\n\n| File | Purpose |\n|---|---|\n| `queue.rs` | Priority queue. |\n",
        ),
        (
            "docs/arch.md",
            "# Architecture\n## Scheduling\nThe scheduler dispatches queued tasks to workers using a priority queue.\n",
        ),
    ] {
        let target = root.join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, body).unwrap();
    }
}

impl Run {
    pub async fn new(provider: ScriptedProvider, setup: Setup) -> Self {
        let knowledge_cache = setup
            .repository
            .as_ref()
            .map(|_| tempfile::tempdir().expect("knowledge cache"));
        let knowledge = setup.repository.as_ref().and_then(|settings| {
            querymt_agent_knowledge::RepositoryKnowledgeRegistry::from_settings_in(
                settings,
                knowledge_cache.as_ref().unwrap().path().join("config"),
            )
        });
        let context_window = setup.context_window;
        let fixture = UndoTestFixture::with_factory_configured(
            Arc::new(ScriptedFactory(provider.clone())),
            setup.stages,
            setup.middleware,
            move |mut builder| {
                if let Some(window) = context_window {
                    builder = builder.with_context_window_override(window);
                }
                if knowledge.is_some() {
                    builder = builder.with_repository_knowledge(knowledge);
                }
                builder
            },
        )
        .await
        .expect("fixture");
        if setup.repository.is_some() {
            write_repository(fixture.worktree.path());
        }
        let store = fixture.storage.session_store();
        let cwd = fixture.worktree.path().to_path_buf();
        let session = store
            .create_session(None, Some(cwd.clone()), None, None)
            .await
            .expect("session")
            .public_id;
        let llm_config = store
            .create_or_get_llm_config(
                &querymt::LLMParams::new()
                    .provider("mock")
                    .model("mock-model"),
            )
            .await
            .expect("llm config");
        store
            .set_session_llm_config(&session, llm_config.id)
            .await
            .expect("bind llm config");
        fixture
            .register_session_actor_with_mcp(
                &session,
                &cwd,
                setup.mcp.unwrap_or_else(McpToolState::empty),
            )
            .await;
        provider
            .0
            .reload
            .set((fixture.handle.config.provider.clone(), session.clone()))
            .ok()
            .expect("the reload target is set once");
        Self {
            fixture,
            provider,
            session,
            _knowledge_cache: knowledge_cache,
        }
    }

    pub async fn prompt(&self, text: &str) {
        self.fixture
            .prompt_to_completion(&self.session, text)
            .await
            .expect("run completes");
    }

    /// Accept `text` as steering of the active run while request number `at`
    /// is being answered, so it is waiting when the reply's tool calls start.
    pub async fn steer_at_request(&self, at: usize, text: &'static str) {
        let hook = self.steering_hook(text).await;
        self.provider
            .0
            .before_reply
            .set((at, hook))
            .ok()
            .expect("one steering hook");
    }

    /// A hook that accepts `text` as steering of the session's active run.
    pub async fn steering_hook(&self, text: &'static str) -> Hook {
        use crate::acp::protocol::{ContentBlock, TextContent};
        use querymt_agent_core::events::AgentEventKind;

        let actor = self
            .fixture
            .handle
            .local_session_ref(&self.session)
            .await
            .expect("session actor");
        let events = Arc::new(tokio::sync::Mutex::new(
            self.fixture.handle.config.subscribe_events(),
        ));
        let session = self.session.clone();
        Arc::new(move || {
            let (actor, events, session) = (actor.clone(), events.clone(), session.clone());
            Box::pin(async move {
                let mut events = events.lock().await;
                let run_id = loop {
                    let envelope = events.try_recv().expect("the run has started");
                    if envelope.session_id() == session
                        && let AgentEventKind::RunStarted { run_id, .. } = envelope.kind()
                    {
                        break run_id.clone();
                    }
                };
                actor
                    .steer(
                        session,
                        run_id,
                        vec![ContentBlock::Text(TextContent::new(text))],
                    )
                    .await
                    .expect("steering is accepted");
            })
        })
    }

    pub async fn stored(&self) -> Vec<querymt_agent_core::model::AgentMessage> {
        self.fixture
            .storage
            .session_store()
            .get_history(&self.session)
            .await
            .expect("history")
    }

    /// The run made `requests` model requests and every one matched a reload.
    pub fn assert_matches_a_reload(&self, requests: usize) {
        assert_eq!(
            self.provider.seen().len(),
            requests,
            "number of model requests"
        );
        let divergences = self.provider.divergences();
        assert!(
            divergences.is_empty(),
            "a request differs from a reload of the session:\n{}",
            divergences.join("\n")
        );
    }
}

/// The `_meta.querymt.messageId` of a prompt response.
pub fn response_message_id(response: &crate::acp::protocol::PromptResponse) -> Option<String> {
    response
        .meta
        .as_ref()?
        .get("querymt")?
        .get("messageId")?
        .as_str()
        .map(str::to_owned)
}
