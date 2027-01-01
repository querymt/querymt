//! How a run obtains its model (spec `provider-resolution`, "A run resolves its
//! model once, before its first middleware hook" and "A run whose provider
//! cannot be built fails before any hook").
//!
//! Every test sends a prompt through the session actor with a provider factory
//! that counts its builds, so they hold wherever the run resolves its model.

use crate::acp::protocol::{
    CancelNotification, ContentBlock, PromptRequest, PromptResponse, StopReason, TextContent,
};
use crate::middleware::{EndVerdict, HookCx, Middleware, StepVerdict, TurnInfo, TurnMiddleware};
use crate::send_agent::SendAgent;
use crate::test_utils::{Act, ScriptedMiddleware, UnbuildableProviderFactory, UndoTestFixture};
use agent_client_protocol::ErrorCode;
use async_trait::async_trait;
use querymt::chat::{ChatCall, ChatCapabilities, ChatOutput, ChatRole, FinishReason, Tool};
use querymt::error::LLMError;
use querymt::plugin::{Fut, LLMProviderFactory};
use querymt::{LLMProvider, Usage};
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_core::session::backend::StorageBackend;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The provider code of a failed provider, as the client sees it.
const PROVIDER_FAILURE: i32 = -32010;

// ---- a provider and a factory that count ----

/// A provider that answers every request with `done` and counts them.
#[derive(Clone)]
struct CountingProvider {
    chats: Arc<AtomicUsize>,
    capabilities: ChatCapabilities,
}

#[async_trait]
impl querymt::chat::ChatProvider for CountingProvider {
    fn capabilities(&self) -> ChatCapabilities {
        self.capabilities
    }

    async fn chat(&self, _call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        self.chats.fetch_add(1, Ordering::SeqCst);
        Ok(ChatOutput::from_projections(
            None,
            Some("done".into()),
            None,
            Some(Usage {
                input_tokens: 10,
                output_tokens: 5,
                ..Usage::default()
            }),
            Some(FinishReason::Stop),
        ))
    }
}

#[async_trait]
impl querymt::completion::CompletionProvider for CountingProvider {
    async fn complete(
        &self,
        _: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, LLMError> {
        Err(LLMError::NotImplemented("counting".into()))
    }
}

#[async_trait]
impl querymt::embedding::EmbeddingProvider for CountingProvider {
    async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        Err(LLMError::NotImplemented("counting".into()))
    }
}

impl LLMProvider for CountingProvider {
    fn tools(&self) -> Option<&[Tool]> {
        None
    }
}

/// A factory named `mock` whose first `failures` builds fail with a retryable
/// error that asks to wait `retry_after_secs`, and whose later builds return a
/// [`CountingProvider`].
struct FlakyFactory {
    provider: CountingProvider,
    failures: AtomicUsize,
    retry_after_secs: u64,
    /// Every call of `from_config`, failed or not.
    attempts: Arc<AtomicUsize>,
    /// The calls that built a provider.
    builds: Arc<AtomicUsize>,
}

impl LLMProviderFactory for FlakyFactory {
    fn name(&self) -> &str {
        "mock"
    }

    fn config_schema(&self) -> String {
        "{}".to_string()
    }

    fn from_config(&self, _cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        let failing = self
            .failures
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if failing {
            return Err(LLMError::RateLimited {
                message: "busy".into(),
                retry_after_secs: Some(self.retry_after_secs),
            });
        }
        self.builds.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(self.provider.clone()))
    }

    fn list_models<'a>(&'a self, _cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        Box::pin(async { Ok(vec!["mock-model".to_string()]) })
    }
}

/// What a test reads after the run.
struct Counters {
    chats: Arc<AtomicUsize>,
    attempts: Arc<AtomicUsize>,
    builds: Arc<AtomicUsize>,
}

impl Counters {
    fn chats(&self) -> usize {
        self.chats.load(Ordering::SeqCst)
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }

    fn builds(&self) -> usize {
        self.builds.load(Ordering::SeqCst)
    }
}

fn flaky(
    failures: usize,
    retry_after_secs: u64,
    capabilities: ChatCapabilities,
) -> (Arc<FlakyFactory>, Counters) {
    let counters = Counters {
        chats: Arc::new(AtomicUsize::new(0)),
        attempts: Arc::new(AtomicUsize::new(0)),
        builds: Arc::new(AtomicUsize::new(0)),
    };
    let factory = FlakyFactory {
        provider: CountingProvider {
            chats: counters.chats.clone(),
            capabilities,
        },
        failures: AtomicUsize::new(failures),
        retry_after_secs,
        attempts: counters.attempts.clone(),
        builds: counters.builds.clone(),
    };
    (Arc::new(factory), counters)
}

// ---- a session to prompt ----

/// A session bound to the `mock` provider, with its actor registered.
async fn session_on(fixture: &UndoTestFixture) -> String {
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
        .register_session_actor_with_mcp(&session, &cwd, crate::agent::core::McpToolState::empty())
        .await;
    session
}

async fn prompt(
    fixture: &UndoTestFixture,
    session: &str,
    text: &str,
) -> Result<PromptResponse, agent_client_protocol::Error> {
    let request = PromptRequest::new(
        session.to_owned(),
        vec![ContentBlock::Text(TextContent::new(text))],
    );
    SendAgent::prompt(&fixture.handle, request).await
}

/// Every event of `session` up to and including its next `RunCompleted`. The
/// events reach the subscriber through the fanout task, so a test that wants
/// all the events of a run waits for its end and does not drain what happens
/// to have arrived.
async fn events_until_run_completed(
    events: &mut tokio::sync::broadcast::Receiver<
        std::sync::Arc<querymt_agent_core::events::EventEnvelope>,
    >,
    session: &str,
) -> Vec<AgentEventKind> {
    let mut seen = Vec::new();
    let wait = async {
        loop {
            let envelope = events.recv().await.expect("event stream");
            if envelope.session_id() != session {
                continue;
            }
            let done = matches!(envelope.kind(), AgentEventKind::RunCompleted { .. });
            seen.push(envelope.kind().clone());
            if done {
                break;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), wait)
        .await
        .expect("the run completes");
    seen
}

async fn user_prompts(fixture: &UndoTestFixture, session: &str) -> usize {
    fixture
        .storage
        .session_store()
        .get_history(session)
        .await
        .expect("history")
        .iter()
        .filter(|message| message.role == ChatRole::User)
        .count()
}

async fn prompt_recording(
    fixture: &UndoTestFixture,
    session: &str,
) -> (ContentBlock, agent_client_protocol::Error) {
    // A mono PCM WAV with one synthetic sample.
    let recording = serde_json::from_value::<ContentBlock>(serde_json::json!({
        "type": "audio",
        "mimeType": "audio/wav",
        "data": "UklGRiYAAABXQVZFZm10IBAAAAABAAEAgD4AAAB9AAACABAAZGF0YQIAAAABAA==",
    }))
    .unwrap();
    let request = PromptRequest::new(session.to_owned(), vec![recording.clone()]);
    let error = SendAgent::prompt(&fixture.handle, request)
        .await
        .expect_err("the turn should fail");
    (recording, error)
}

// ---- scenarios ----

#[tokio::test]
async fn a_model_that_cannot_hear_recordings_fails_after_storing_the_prompt() {
    let (factory, counters) = flaky(0, 0, ChatCapabilities::NONE);
    let fixture = UndoTestFixture::with_factory(factory, None, vec![])
        .await
        .expect("fixture");
    let session = session_on(&fixture).await;
    let mut events = fixture.handle.config.subscribe_events();

    let (recording, error) = prompt_recording(&fixture, &session).await;
    let expected = "The selected model can't hear recordings. Choose one that can, or send text.";
    assert_eq!(error.code, ErrorCode::new(-32602));
    assert_eq!(error.message, expected);
    let events = events_until_run_completed(&mut events, &session).await;
    assert!(events.iter().any(|kind| matches!(
        kind, AgentEventKind::Error { message } if message == expected
    )));
    assert_eq!(counters.builds(), 1);
    assert_eq!(counters.chats(), 0);

    let history = fixture
        .storage
        .session_store()
        .get_history(&session)
        .await
        .unwrap();
    assert!(history.iter().flat_map(|message| &message.parts).any(|part| matches!(
        part, querymt_agent_core::model::MessagePart::Prompt { blocks } if blocks.as_slice() == std::slice::from_ref(&recording)
    )));
}

/// Scenario "Provider cannot be built", even with a recording in the prompt.
#[tokio::test]
async fn provider_cannot_be_built_with_a_recording() {
    let watching = ScriptedMiddleware::default();
    let fixture = UndoTestFixture::with_factory(
        Arc::new(UnbuildableProviderFactory),
        None,
        vec![Arc::new(watching.clone())],
    )
    .await
    .expect("fixture");
    let session = session_on(&fixture).await;
    let mut events = fixture.handle.config.subscribe_events();

    let (_, error) = prompt_recording(&fixture, &session).await;

    // The structured provider failure reaches the client; the `Error` event
    // carries the text that names the provider initialization.
    assert_eq!(error.code, ErrorCode::new(PROVIDER_FAILURE), "{error:?}");
    let messages: Vec<String> = events_until_run_completed(&mut events, &session)
        .await
        .into_iter()
        .filter_map(|kind| match kind {
            AgentEventKind::Error { message } => Some(message),
            _ => None,
        })
        .collect();
    assert!(
        messages
            .iter()
            .any(|message| message.contains("provider initialization")),
        "an error names provider initialization: {messages:?}"
    );
    assert_eq!(
        user_prompts(&fixture, &session).await,
        1,
        "prompt is stored"
    );
    assert!(
        watching.calls().is_empty(),
        "no hook runs before the provider exists: {:?}",
        watching.calls()
    );
}

/// Scenario "Provider is built after a transient failure".
#[tokio::test]
async fn provider_is_built_after_a_transient_failure() {
    let (factory, counters) = flaky(1, 0, ChatCapabilities::NONE);
    let fixture = UndoTestFixture::with_factory(factory, None, vec![])
        .await
        .expect("fixture");
    let session = session_on(&fixture).await;

    let response = prompt(&fixture, &session, "hello")
        .await
        .expect("the run continues once the provider is built");

    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert_eq!(counters.attempts(), 2, "one failed build, one that worked");
    assert_eq!(counters.builds(), 1);
    assert_eq!(counters.chats(), 1, "the model request was sent");
}

/// Reads the capabilities of the model profile the first hook is given.
struct ProfileProbe(Arc<Mutex<Option<ChatCapabilities>>>);

impl Middleware for ProfileProbe {
    fn name(&self) -> &'static str {
        "ProfileProbe"
    }

    fn begin_turn(&self, _turn: &TurnInfo<'_>) -> Box<dyn TurnMiddleware> {
        Box::new(ProbeTurn(self.0.clone()))
    }
}

struct ProbeTurn(Arc<Mutex<Option<ChatCapabilities>>>);

#[async_trait]
impl TurnMiddleware for ProbeTurn {
    async fn on_turn_start(
        &mut self,
        cx: &mut HookCx<'_>,
    ) -> crate::middleware::Result<StepVerdict> {
        *self.0.lock().unwrap() = Some(cx.profile().capabilities);
        Ok(StepVerdict::Proceed)
    }
}

/// Scenario "Turn-start hook sees the model's capabilities". The first build
/// fails, so a profile read around that failure would be empty.
#[tokio::test]
async fn turn_start_hook_sees_the_models_capabilities() {
    let declared: ChatCapabilities = serde_json::from_str(
        r#"{"streaming":false,"options":{"max_tokens":true,"reasoning_effort":false}}"#,
    )
    .expect("capabilities parse");
    let seen = Arc::new(Mutex::new(None));
    let (factory, _counters) = flaky(1, 0, declared);
    let fixture =
        UndoTestFixture::with_factory(factory, None, vec![Arc::new(ProfileProbe(seen.clone()))])
            .await
            .expect("fixture");
    let session = session_on(&fixture).await;

    prompt(&fixture, &session, "hello").await.expect("run");

    let seen = seen.lock().unwrap().expect("the first hook ran");
    assert_eq!(seen, declared);
    assert!(seen.options.max_tokens);
}

/// Scenario "Run cancelled while its provider is resolved". The provider
/// cannot be built and asks for a wait an hour long; the run is cancelled
/// during that wait.
#[tokio::test]
async fn run_cancelled_while_its_provider_is_resolved() {
    let (factory, counters) = flaky(usize::MAX, 3600, ChatCapabilities::NONE);
    let fixture = UndoTestFixture::with_factory(factory, None, vec![])
        .await
        .expect("fixture");
    let session = session_on(&fixture).await;
    let mut events = fixture.handle.config.subscribe_events();

    let cancel = async {
        let wait = async {
            loop {
                let envelope = events.recv().await.expect("event stream");
                if envelope.session_id() == session
                    && matches!(
                        envelope.kind(),
                        AgentEventKind::RateLimited { .. } | AgentEventKind::LlmRetryWait { .. }
                    )
                {
                    break;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .expect("the run waits to retry building its provider");
        SendAgent::cancel(&fixture.handle, CancelNotification::new(session.clone()))
            .await
            .expect("cancel");
    };
    let (response, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(prompt(&fixture, &session, "hello"), cancel)
    })
    .await
    .expect("the cancelled run ends");

    assert_eq!(
        response
            .expect("a cancelled run is not an error")
            .stop_reason,
        StopReason::Cancelled
    );
    assert_eq!(counters.chats(), 0, "no model request is sent");
    assert_eq!(counters.attempts(), 1, "the wait was cut short");
}

/// A factory named `mock` whose `from_config` blocks its thread until it is
/// released, as a native plugin does while it loads (or downloads) a model.
struct BlockingFactory {
    provider: CountingProvider,
    /// Told when `from_config` has started.
    entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    /// `from_config` returns once this is sent to (or after a bound, so a
    /// failing test ends instead of hanging).
    release: Mutex<std::sync::mpsc::Receiver<()>>,
    /// Set when `from_config` has returned.
    opened: Arc<std::sync::atomic::AtomicBool>,
    /// `from_config` calls so far. Only the first one blocks.
    opens: AtomicUsize,
    /// `from_config` calls running now, and the most that ever ran at once.
    running: AtomicUsize,
    most_running: AtomicUsize,
}

impl BlockingFactory {
    fn new(
        provider: CountingProvider,
        entered: tokio::sync::oneshot::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
        opened: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self {
            provider,
            entered: Mutex::new(Some(entered)),
            release: Mutex::new(release),
            opened,
            opens: AtomicUsize::new(0),
            running: AtomicUsize::new(0),
            most_running: AtomicUsize::new(0),
        }
    }
}

impl LLMProviderFactory for BlockingFactory {
    fn name(&self) -> &str {
        "mock"
    }

    fn config_schema(&self) -> String {
        "{}".to_string()
    }

    fn from_config(&self, _cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.most_running.fetch_max(now, Ordering::SeqCst);
        if self.opens.fetch_add(1, Ordering::SeqCst) == 0 {
            if let Some(entered) = self.entered.lock().unwrap().take() {
                let _ = entered.send(());
            }
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5));
            self.opened.store(true, Ordering::SeqCst);
        }
        self.running.fetch_sub(1, Ordering::SeqCst);
        Ok(Box::new(self.provider.clone()))
    }

    fn list_models<'a>(&'a self, _cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        Box::pin(async { Ok(vec!["mock-model".to_string()]) })
    }
}

/// A run is cancelled while its provider is being opened, and the open blocks
/// its thread (a native plugin loading its model). The cancellation ends the
/// run at once: the open does not hold the executor the cancellation needs.
/// (The test runtime has one thread, so an open on it would hold everything.)
#[tokio::test]
async fn run_cancelled_while_its_provider_is_opened() {
    let chats = Arc::new(AtomicUsize::new(0));
    let opened = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let factory = Arc::new(BlockingFactory::new(
        CountingProvider {
            chats: chats.clone(),
            capabilities: ChatCapabilities::NONE,
        },
        entered_tx,
        release_rx,
        opened.clone(),
    ));
    let fixture = UndoTestFixture::with_factory(factory, None, vec![])
        .await
        .expect("fixture");
    let session = session_on(&fixture).await;
    let mut events = fixture.handle.config.subscribe_events();

    let cancel = async {
        entered_rx.await.expect("the provider open starts");
        SendAgent::cancel(&fixture.handle, CancelNotification::new(session.clone()))
            .await
            .expect("cancel");
    };
    let (response, ()) = tokio::join!(prompt(&fixture, &session, "hello"), cancel);
    let run_ended = events_until_run_completed(&mut events, &session)
        .await
        .into_iter()
        .any(|kind| matches!(kind, AgentEventKind::RunCompleted { .. }));
    // Read after the run's end was recorded: the open must still be blocked.
    let still_opening = !opened.load(Ordering::SeqCst);
    // Let the open finish, so its thread does not outlive the test.
    let _ = release_tx.send(());

    assert_eq!(
        response
            .expect("a cancelled run is not an error")
            .stop_reason,
        StopReason::Cancelled
    );
    assert!(still_opening, "the run ended before the open returned");
    assert!(run_ended, "the cancelled run records its end");
    assert_eq!(chats.load(Ordering::SeqCst), 0, "no model request is sent");
}

/// A run is cancelled while its provider is being opened, and the next run
/// starts at once. The next open waits until the cancelled one has returned,
/// so a native plugin never loads its model twice at the same time, and then
/// takes what the cancelled open produced instead of loading the model again.
#[tokio::test]
async fn next_open_waits_for_a_cancelled_open() {
    let chats = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let factory = Arc::new(BlockingFactory::new(
        CountingProvider {
            chats: chats.clone(),
            capabilities: ChatCapabilities::NONE,
        },
        entered_tx,
        release_rx,
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    ));
    let fixture = UndoTestFixture::with_factory(factory.clone(), None, vec![])
        .await
        .expect("fixture");
    let session = session_on(&fixture).await;

    let cancel = async {
        entered_rx.await.expect("the provider open starts");
        SendAgent::cancel(&fixture.handle, CancelNotification::new(session.clone()))
            .await
            .expect("cancel");
    };
    let (first, ()) = tokio::join!(prompt(&fixture, &session, "hello"), cancel);
    assert_eq!(
        first.expect("a cancelled run is not an error").stop_reason,
        StopReason::Cancelled
    );

    let second = prompt(&fixture, &session, "again");
    tokio::pin!(second);
    let waited = tokio::time::timeout(Duration::from_millis(300), &mut second).await;
    assert!(waited.is_err(), "the next run waits for the cancelled open");
    assert_eq!(
        factory.opens.load(Ordering::SeqCst),
        1,
        "the next open has not started"
    );

    let _ = release_tx.send(());
    let second = tokio::time::timeout(Duration::from_secs(10), second)
        .await
        .expect("the next run ends")
        .expect("the next run succeeds");
    assert_eq!(second.stop_reason, StopReason::EndTurn);
    assert_eq!(
        factory.opens.load(Ordering::SeqCst),
        1,
        "the next run took the cancelled open's provider, not a second load"
    );
    assert_eq!(
        factory.most_running.load(Ordering::SeqCst),
        1,
        "the opens never overlapped"
    );
    assert_eq!(chats.load(Ordering::SeqCst), 1);
}

/// Scenario "Provider is built once for a run with several requests": the end
/// of the run is continued twice, so the run sends three requests.
#[tokio::test]
async fn provider_is_built_once_for_a_run_with_several_requests() {
    let continuer = ScriptedMiddleware::default().turn_end([
        Act::Notice("one more check", EndVerdict::Continue),
        Act::Notice("and another", EndVerdict::Continue),
        Act::Say(EndVerdict::Finish),
    ]);
    let (factory, counters) = flaky(0, 0, ChatCapabilities::NONE);
    let fixture = UndoTestFixture::with_factory(factory, None, vec![Arc::new(continuer)])
        .await
        .expect("fixture");
    let session = session_on(&fixture).await;

    prompt(&fixture, &session, "hello").await.expect("run");

    assert_eq!(counters.chats(), 3, "three model requests");
    assert_eq!(counters.attempts(), 1, "the provider was built once");
    assert_eq!(counters.builds(), 1);
}

/// Scenario "Manual compaction with a provider that cannot be built". The
/// first prompt fails and leaves its message in the history, so there is
/// something to compact.
#[tokio::test]
async fn manual_compaction_with_a_provider_that_cannot_be_built() {
    let fixture = UndoTestFixture::with_factory(Arc::new(UnbuildableProviderFactory), None, vec![])
        .await
        .expect("fixture");
    let session = session_on(&fixture).await;
    // The prompt returns before its run is recorded as completed, so wait for
    // that event: left in the stream, it would end the collection below at
    // the first run instead of the `/compact` run.
    let mut events = fixture.handle.config.subscribe_events();
    prompt(&fixture, &session, "hello")
        .await
        .expect_err("the provider cannot be built");
    events_until_run_completed(&mut events, &session).await;

    let error = prompt(&fixture, &session, "/compact")
        .await
        .expect_err("compaction needs the provider");

    assert_eq!(error.code, ErrorCode::new(PROVIDER_FAILURE), "{error:?}");
    let compaction_events: Vec<AgentEventKind> = events_until_run_completed(&mut events, &session)
        .await
        .into_iter()
        .filter(|kind| {
            matches!(
                kind,
                AgentEventKind::CompactionStart { .. } | AgentEventKind::CompactionEnd { .. }
            )
        })
        .collect();
    assert!(
        compaction_events.is_empty(),
        "nothing of the compaction started: {compaction_events:?}"
    );
}
