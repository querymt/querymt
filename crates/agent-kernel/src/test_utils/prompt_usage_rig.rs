//! The rig of the turn-usage and context-window-announcement tests: a mock
//! provider that follows a script, and the helpers to drive a prompt and read
//! the durable events. Moved here from `agent/prompt_usage_tests.rs` in task 9.2
//! (verbatim, visibility `pub`): the tests that stay and the two that moved to
//! `acp/prompt_usage_tests.rs` use one definition.

use crate::acp::protocol::{ContentBlock, PromptRequest, PromptResponse, TextContent};
use crate::middleware::EndVerdict;
use crate::send_agent::SendAgent;
use crate::test_utils::{Act, ScriptedMiddleware, UndoTestFixture};
use async_trait::async_trait;
use querymt::chat::{ChatCall, ChatCapabilities, ChatOutput, FinishReason, Tool};
use querymt::error::LLMError;
use querymt::plugin::{Fut, LLMProviderFactory};
use querymt::{LLMProvider, Usage};
use querymt_agent_core::session::backend::StorageBackend;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

/// What the mock provider does with request number `index`: answer with the
/// reported usage (`None`: no usage reported), or hang until the run is
/// cancelled.
#[derive(Clone, Copy)]
pub enum Step {
    Answer(Option<(u32, u32)>),
    Hang,
}

#[derive(Clone)]
pub struct MockProvider {
    pub script: Arc<dyn Fn(usize) -> Step + Send + Sync>,
    pub requests: Arc<AtomicUsize>,
    /// Notified when a request hangs, so the test can cancel the run.
    pub hung: Arc<Notify>,
    /// The context window the provider reports, when it reports one.
    pub window: Option<std::num::NonZeroU64>,
    /// Session `max_tokens` written into the LLM config (output reserve).
    pub reserve: Option<u32>,
}

#[async_trait]
impl querymt::chat::ChatProvider for MockProvider {
    fn capabilities(&self) -> ChatCapabilities {
        match self.window {
            Some(window) => ChatCapabilities::NONE.with_context_window(window),
            None => ChatCapabilities::NONE,
        }
    }

    async fn chat(&self, _call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        let index = self.requests.fetch_add(1, Ordering::SeqCst);
        match (self.script)(index) {
            Step::Answer(usage) => Ok(ChatOutput::from_projections(
                None,
                Some("done".into()),
                None,
                usage.map(|(input_tokens, output_tokens)| Usage {
                    input_tokens,
                    output_tokens,
                    ..Usage::default()
                }),
                Some(FinishReason::Stop),
            )),
            Step::Hang => {
                self.hung.notify_one();
                std::future::pending().await
            }
        }
    }
}

#[async_trait]
impl querymt::completion::CompletionProvider for MockProvider {
    async fn complete(
        &self,
        _: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, LLMError> {
        Err(LLMError::NotImplemented("mock".into()))
    }
}

#[async_trait]
impl querymt::embedding::EmbeddingProvider for MockProvider {
    async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        Err(LLMError::NotImplemented("mock".into()))
    }
}

impl LLMProvider for MockProvider {
    fn tools(&self) -> Option<&[Tool]> {
        None
    }
}

pub struct MockFactory(MockProvider);

impl LLMProviderFactory for MockFactory {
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

/// Like [`session_with`], on a provider that reports `window` as its context
/// window.
pub async fn session_reporting(
    window: Option<u64>,
    continues: usize,
    script: impl Fn(usize) -> Step + Send + Sync + 'static,
) -> (UndoTestFixture, String, MockProvider) {
    session_reporting_reserved(window, None, continues, script).await
}

/// Like [`session_reporting`], with an explicit session output reserve.
pub async fn session_reporting_reserved(
    window: Option<u64>,
    reserve: Option<u32>,
    continues: usize,
    script: impl Fn(usize) -> Step + Send + Sync + 'static,
) -> (UndoTestFixture, String, MockProvider) {
    let provider = MockProvider {
        script: Arc::new(script),
        requests: Arc::new(AtomicUsize::new(0)),
        hung: Arc::new(Notify::new()),
        window: window.and_then(std::num::NonZeroU64::new),
        reserve,
    };
    // The end of every run is continued `continues` times; later runs finish
    // at once (the script is exhausted into `Finish`).
    let mut acts: Vec<_> = (0..continues)
        .map(|_| Act::Notice("one more check", EndVerdict::Continue))
        .collect();
    acts.push(Act::Say(EndVerdict::Finish));
    let middleware = ScriptedMiddleware::default().turn_end(acts);
    let fixture = UndoTestFixture::with_factory(
        Arc::new(MockFactory(provider.clone())),
        None,
        vec![Arc::new(middleware)],
    )
    .await
    .expect("fixture");
    let store = fixture.storage.session_store();
    let cwd = fixture.worktree.path().to_path_buf();
    let session = store
        .create_session(None, Some(cwd.clone()), None, None)
        .await
        .expect("session")
        .public_id;
    let mut params = querymt::LLMParams::new()
        .provider("mock")
        .model("mock-model");
    if let Some(reserve) = provider.reserve {
        params = params.max_tokens(reserve);
    }
    let llm_config = store
        .create_or_get_llm_config(&params)
        .await
        .expect("llm config");
    store
        .set_session_llm_config(&session, llm_config.id)
        .await
        .expect("bind llm config");
    fixture
        .register_session_actor_with_mcp(&session, &cwd, crate::agent::core::McpToolState::empty())
        .await;
    (fixture, session, provider)
}

pub async fn prompt(
    fixture: &UndoTestFixture,
    session: &str,
    text: &str,
) -> Result<PromptResponse, agent_client_protocol::Error> {
    let request = PromptRequest::new(
        session.to_owned(),
        vec![ContentBlock::Text(TextContent::new(text))],
    );
    tokio::time::timeout(
        Duration::from_secs(20),
        SendAgent::prompt(&fixture.handle, request),
    )
    .await
    .expect("the prompt finishes")
}

/// The durable events of `session`, in order.
pub async fn durable_events(
    fixture: &UndoTestFixture,
    session: &str,
) -> Vec<querymt_agent_core::events::AgentEvent> {
    fixture
        .storage
        .event_journal()
        .load_session_stream(session, None, None)
        .await
        .expect("durable events")
        .into_iter()
        .map(querymt_agent_core::events::AgentEvent::from)
        .collect()
}

/// The `context_limit` of every `provider_changed` among `events`, with its
/// position.
pub fn announced_limits(
    events: &[querymt_agent_core::events::AgentEvent],
) -> Vec<(usize, Option<u64>)> {
    use querymt_agent_core::events::AgentEventKind;
    events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| match &event.kind {
            AgentEventKind::ProviderChanged { context_limit, .. } => Some((index, *context_limit)),
            _ => None,
        })
        .collect()
}
