//! The fixtures of the output-limit tests of `transitions.rs`: a provider that streams timed
//! chunks (with its factory and resolver), the fixture that builds a runtime over it, and
//! forwarding wrappers over the state-machine transitions. A gated fixture module (task 8.8,
//! deviations.md DEV-149 tests point 1.4, DEV-154): `pub` only under `test-support`, so the
//! tests that move with `OutputLimitRecoveryMiddleware` can drive the loop. The kernel tests
//! that used these items keep their bodies and import them from here.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use querymt::chat::{ChatCall, ChatOutput, FinishReason, StreamChunk};
use querymt::error::LLMError;

use crate::agent::agent_config::KernelContext;
use crate::agent::execution::transitions::{
    call_llm_in_test, transition_after_llm, transition_before_llm_call_in_test,
};
use crate::agent::execution::turn::{Turn, TurnEnv};
use crate::agent::execution::{Step, TurnError};
use crate::middleware::{LlmResponse, PreparedModelRequest};
use crate::test_utils::TestAgent;

/// `transition_before_llm_call` over the history the turn holds.
pub async fn before_llm_call(
    config: &KernelContext,
    env: &TurnEnv,
    turn: &mut Turn,
) -> Result<Step, TurnError> {
    transition_before_llm_call_in_test(config, env, turn).await
}

/// The model call of `request`, over the model the fixture's environment holds.
pub async fn call_llm(
    config: &KernelContext,
    request: &PreparedModelRequest,
    env: &TurnEnv,
    turn: &mut Turn,
) -> Result<Step, TurnError> {
    call_llm_in_test(config, request, env, turn).await
}

/// The transition after a reply (`response` is the reply to record).
pub async fn after_llm(
    config: &KernelContext,
    response: &LlmResponse,
    env: &TurnEnv,
    turn: &mut Turn,
) -> Result<Step, TurnError> {
    transition_after_llm(config, response, env, turn).await
}

/// Sets the model profile the turn's environment holds (an accessor: the field stays
/// private; deviations.md DEV-163).
pub fn set_model_profile(env: &mut TurnEnv, profile: Arc<crate::middleware::ModelProfile>) {
    env.model.profile = profile;
}

/// Store the notices the turn has queued.
pub async fn store_pending_notices(env: &TurnEnv, turn: &mut Turn) -> Result<(), TurnError> {
    crate::agent::execution::store_pending_notices(env, turn).await
}

pub type TimedChunks = Result<Vec<(u64, Result<StreamChunk, LLMError>)>, LLMError>;

#[derive(Clone)]
pub(crate) struct TimedProvider {
    pub(crate) attempts: Arc<std::sync::Mutex<std::collections::VecDeque<TimedChunks>>>,
    pub(crate) clock: Arc<std::sync::Mutex<(Option<Instant>, Option<f64>)>>,
    streaming: bool,
    /// Per-request options each physical request was sent with.
    pub(crate) options_seen: Arc<std::sync::Mutex<Vec<querymt::chat::GenerationOptions>>>,
    /// Options the provider claims to honour.
    pub(crate) support: Arc<std::sync::Mutex<querymt::chat::GenerationOptionSupport>>,
    /// Whether the provider declares `tool_updates`.
    pub(crate) tool_updates: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait::async_trait]
impl querymt::chat::ChatProvider for TimedProvider {
    fn capabilities(&self) -> querymt::chat::ChatCapabilities {
        querymt::chat::ChatCapabilities::NONE
            .with_streaming(self.streaming)
            .with_options(*self.support.lock().unwrap())
            .with_tool_updates(self.tool_updates.load(std::sync::atomic::Ordering::Relaxed))
    }
    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        self.options_seen.lock().unwrap().push(call.options);
        Ok(ChatOutput::from_projections(
            None,
            Some("SECRET_RESPONSE".into()),
            None,
            None,
            Some(FinishReason::Stop),
        ))
    }
    async fn chat_stream(
        &self,
        call: &ChatCall<'_>,
    ) -> Result<querymt::chat::ChatStream, LLMError> {
        self.options_seen.lock().unwrap().push(call.options);
        self.clock
            .lock()
            .unwrap()
            .0
            .get_or_insert_with(Instant::now);
        tokio::time::sleep(Duration::from_millis(20)).await;
        let chunks = self
            .attempts
            .lock()
            .unwrap()
            .pop_front()
            .expect("physical attempt")?;
        let pending_tail = !chunks
            .iter()
            .any(|(_, chunk)| chunk.as_ref().is_ok_and(querymt::chat::chunk_is_terminal));
        let clock = self.clock.clone();
        Ok(Box::pin(
            futures_util::stream::iter(chunks)
                .then(move |(delay, chunk)| {
                    let clock = clock.clone();
                    async move {
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                        if chunk.is_ok() {
                            let mut clock = clock.lock().unwrap();
                            if clock.1.is_none() {
                                clock.1 = Some(clock.0.unwrap().elapsed().as_secs_f64());
                            }
                        }
                        chunk
                    }
                })
                .chain(futures_util::stream::pending().take(usize::from(pending_tail))),
        ))
    }
}
#[async_trait::async_trait]
impl querymt::completion::CompletionProvider for TimedProvider {
    async fn complete(
        &self,
        _: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, LLMError> {
        Err(LLMError::NotImplemented("test".into()))
    }
}
#[async_trait::async_trait]
impl querymt::embedding::EmbeddingProvider for TimedProvider {
    async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        Err(LLMError::NotImplemented("test".into()))
    }
}
impl querymt::LLMProvider for TimedProvider {}

/// The factory behind the timed provider.
pub struct TimedFactory {
    pub(crate) provider: TimedProvider,
    pub(crate) binding: std::sync::Mutex<serde_json::Value>,
    pub(crate) configs: std::sync::Mutex<Vec<serde_json::Value>>,
    pub(crate) resolutions: AtomicUsize,
    identity: Option<String>,
    name: &'static str,
}
impl TimedFactory {
    /// The generation options the provider claims to honour from now on.
    pub fn set_support(&self, support: querymt::chat::GenerationOptionSupport) {
        *self.provider.support.lock().unwrap() = support;
    }

    /// The options each physical request was sent with, in order.
    pub fn options_seen(&self) -> Vec<querymt::chat::GenerationOptions> {
        self.provider.options_seen.lock().unwrap().clone()
    }
}
impl querymt::plugin::LLMProviderFactory for TimedFactory {
    fn name(&self) -> &str {
        self.name
    }
    fn config_schema(&self) -> String {
        // top_p is deliberately unsupported to exercise final schema pruning.
        serde_json::json!({"type":"object", "properties": {
                    "model":{"type":"string"}, "temperature":{"type":"number"},
                    "max_tokens":{"type":"integer"}, "reasoning_effort":{"type":"string"}
                }, "additionalProperties":false})
        .to_string()
    }
    fn from_config(&self, cfg: &str) -> Result<Box<dyn querymt::LLMProvider>, LLMError> {
        self.configs
            .lock()
            .unwrap()
            .push(serde_json::from_str(cfg).unwrap());
        Ok(Box::new(self.provider.clone()))
    }
    fn list_models<'a>(
        &'a self,
        _: &str,
    ) -> querymt::plugin::Fut<'a, Result<Vec<String>, LLMError>> {
        Box::pin(async { Ok(vec![]) })
    }
}
struct TimedResolver(Arc<TimedFactory>);
#[async_trait::async_trait]
impl querymt::plugin::host::ProviderResolver for TimedResolver {
    async fn resolve(
        &self,
        logical_name: &str,
    ) -> Result<querymt::plugin::host::ProviderBinding, LLMError> {
        let factory = &self.0;
        factory.resolutions.fetch_add(1, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(80)).await;
        Ok(querymt::plugin::host::ProviderBinding {
            logical_name: logical_name.into(),
            factory: factory.clone(),
            static_config: factory.binding.lock().unwrap().clone(),
            implementation_id: factory.identity.clone(),
        })
    }
}
/// A runtime over a timed provider that answers `attempts` in order.
pub async fn timed_fixture(
    streaming: bool,
    attempts: Vec<TimedChunks>,
    name: &'static str,
    identity: Option<&str>,
) -> (TestAgent, Arc<TimedFactory>) {
    use crate::session::backend::StorageBackend;
    let mut fixture = TestAgent::new().await;
    let factory = Arc::new(TimedFactory {
        provider: TimedProvider {
            streaming,
            attempts: Arc::new(std::sync::Mutex::new(attempts.into())),
            clock: Default::default(),
            options_seen: Default::default(),
            support: Default::default(),
            tool_updates: Default::default(),
        },
        binding: std::sync::Mutex::new(
            serde_json::json!({"temperature":0.25, "max_tokens":123, "top_p":0.75}),
        ),
        configs: Default::default(),
        resolutions: AtomicUsize::new(0),
        name,
        identity: identity.map(str::to_owned),
    });
    let provider = crate::session::provider::SessionProvider::new(
        fixture.config.provider.plugin_registry(),
        fixture.storage.session_store(),
        querymt::LLMParams::new()
            .provider("alias")
            .model(if name == "xai" {
                "grok-4.3"
            } else {
                "mock-model"
            })
            .temperature(1.5),
    )
    .with_provider_resolver(Arc::new(TimedResolver(factory.clone())))
    .with_agent_id(Some("parent".into()));
    let mut config = crate::agent::agent_config_builder::AgentConfigBuilder::from_provider(
        fixture.storage.clone(),
        Arc::new(provider),
        fixture.storage.event_journal(),
    )
    .build();
    config.execution_policy.rate_limit.jitter_ratio = 0.0;
    config.execution_policy.rate_limit.default_wait_secs = 0;
    config.execution_policy.rate_limit.transport_wait_secs = 0;
    fixture.config = Arc::new(config);
    fixture.handle = Arc::new(crate::agent::AgentRuntime::from_config(
        fixture.config.clone(),
    ));
    (fixture, factory)
}
