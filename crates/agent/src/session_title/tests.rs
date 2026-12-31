use super::*;
use crate::acp::protocol::{LoadSessionRequest, NewSessionRequest, PromptRequest};
use crate::api::{AgentInfra, AgentProfiles};
use crate::global_services::{CallError, ServiceCatalog, ServiceRegistry};
use crate::profiles::LocalProfileCatalog;
use crate::send_agent::SendAgent as _;
use crate::session::compaction::SessionCompaction;
use crate::session::sqlite_storage::SqliteStorage;
use futures_util::{FutureExt as _, StreamExt as _};
use querymt::chat::{
    ChatCall, ChatCapabilities, ChatOutput, ChatProvider, ChatRole, ChatStream, FinishReason,
    GenerationOptions, StreamChunk, Tool,
};
use querymt::error::LLMError;
use querymt::plugin::{Fut, LLMProviderFactory};
use querymt::{LLMProvider, Usage};
use querymt_agent_core::model::{AgentMessage, MessagePart};
use querymt_agent_core::protocol::ContentBlock;
use querymt_agent_core::session::domain::{ForkOrigin, RevertState};
use querymt_agent_core::session::store::RemoteSessionBookmark;
use querymt_agent_services::accounting::AttemptPurpose;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::RwLock;

const WAIT: Duration = Duration::from_secs(20);
const CONFIG: &str = "[session_title]\nprovider = 'titles'\nmodel = 'title-model'\n";
const USAGE: u32 = 7;

type Chunk = Result<StreamChunk, LLMError>;

/// A provider that records its requests and gives scripted answers.
#[derive(Default)]
struct Model {
    requests: Mutex<Vec<Request>>,
    /// Answers of the next requests; afterwards every answer is `Default title`.
    answers: Mutex<VecDeque<Result<ChatOutput, LLMError>>>,
    /// Held for writing, it keeps requests waiting.
    gate: RwLock<()>,
    capabilities: Mutex<Option<ChatCapabilities>>,
    /// Chunks of the next stream, each after a pause. It then ends.
    script: Mutex<Option<Vec<(Duration, Chunk)>>>,
    /// Time that building the provider takes on a paused clock.
    build_time: Mutex<Duration>,
}

#[derive(Clone)]
struct Request {
    text: String,
    options: GenerationOptions,
    tools: bool,
}

fn says(text: &str) -> ChatOutput {
    ends(text, FinishReason::Stop)
}

fn ends(text: &str, reason: FinishReason) -> ChatOutput {
    let usage = Usage {
        input_tokens: USAGE,
        ..Usage::default()
    };
    ChatOutput::from_projections(None, Some(text.into()), None, Some(usage), Some(reason))
}

impl Model {
    fn next(&self, answer: Result<ChatOutput, LLMError>) {
        self.answers.lock().unwrap().push_back(answer);
    }

    /// Stream the next answer as `chunks`, each after its pause in seconds.
    fn stream(&self, chunks: Vec<(u64, Chunk)>) {
        let mut capabilities = ChatCapabilities::NONE;
        capabilities.streaming = true;
        *self.capabilities.lock().unwrap() = Some(capabilities);
        let chunks = chunks.into_iter();
        let chunks = chunks.map(|(pause, chunk)| (Duration::from_secs(pause), chunk));
        *self.script.lock().unwrap() = Some(chunks.collect());
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    async fn answer(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        self.requests.lock().unwrap().push(Request {
            text: call.messages.iter().map(|message| message.text()).collect(),
            options: call.options,
            tools: call.tools.is_some_and(|tools| !tools.is_empty()),
        });
        drop(self.gate.read().await);
        let next = self.answers.lock().unwrap().pop_front();
        next.unwrap_or_else(|| Ok(says("Default title")))
    }
}

struct Provider(Arc<Model>);

#[async_trait]
impl ChatProvider for Provider {
    fn capabilities(&self) -> ChatCapabilities {
        let capabilities = *self.0.capabilities.lock().unwrap();
        capabilities.unwrap_or(ChatCapabilities::NONE)
    }

    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        if self.capabilities().streaming {
            return Err(LLMError::NotImplemented("only streams".into()));
        }
        self.0.answer(call).await
    }

    async fn chat_stream(&self, call: &ChatCall<'_>) -> Result<ChatStream, LLMError> {
        let output = self.0.answer(call).await?;
        if let Some(script) = self.0.script.lock().unwrap().take() {
            let chunks = futures_util::stream::iter(script);
            return Ok(Box::pin(chunks.then(async |(pause, chunk)| {
                tokio::time::sleep(pause).await;
                chunk
            })));
        }
        let text = output.text().unwrap_or_default();
        let (start, end) = text.split_at(text.len() / 2);
        let chunks = [
            StreamChunk::Text(start.into()),
            StreamChunk::Text(end.into()),
            StreamChunk::Usage(output.usage.clone().unwrap()),
            StreamChunk::Done {
                finish_reason: output.finish_reason.unwrap(),
            },
        ];
        Ok(Box::pin(futures_util::stream::iter(chunks.map(Ok))))
    }
}

#[async_trait]
impl querymt::completion::CompletionProvider for Provider {
    async fn complete(
        &self,
        _: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, LLMError> {
        Err(LLMError::NotImplemented("test".into()))
    }
}

#[async_trait]
impl querymt::embedding::EmbeddingProvider for Provider {
    async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        Err(LLMError::NotImplemented("test".into()))
    }
}

impl LLMProvider for Provider {
    fn tools(&self) -> Option<&[Tool]> {
        None
    }
}

struct Factory(Arc<Model>);

impl LLMProviderFactory for Factory {
    fn name(&self) -> &str {
        "test"
    }

    fn config_schema(&self) -> String {
        "{}".into()
    }

    fn from_config(&self, _: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        let time = std::mem::take(&mut *self.0.build_time.lock().unwrap());
        if !time.is_zero() {
            // The first poll moves the paused clock.
            let _ = tokio::time::advance(time).now_or_never();
        }
        Ok(Box::new(Provider(self.0.clone())))
    }

    fn list_models<'a>(&'a self, _: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// A host with two profiles on the chat provider and the title service.
struct Rig {
    chat: Arc<Model>,
    titles: Arc<Model>,
    store: Arc<dyn SessionStore>,
    registry: ServiceRegistry,
    profiles: AgentProfiles,
    cwd: PathBuf,
}

async fn hosted(config: &str, test: impl AsyncFnOnce(&Rig)) {
    let dir = tempfile::tempdir().unwrap();
    hosted_in(dir.path(), config, test).await;
}

/// Runs `test` in a host whose database stays in `dir`.
async fn hosted_in(dir: &Path, config: &str, test: impl AsyncFnOnce(&Rig)) {
    let (plugins, _plugins_dir) = crate::test_utils::empty_plugin_registry().unwrap();
    let (chat, titles) = (Arc::new(Model::default()), Arc::new(Model::default()));
    plugins.register_static_as("chat", Arc::new(Factory(chat.clone())));
    plugins.register_static_as("titles", Arc::new(Factory(titles.clone())));
    let storage = SqliteStorage::connect(dir.join("sessions.db"))
        .await
        .unwrap();
    let store = Arc::new(storage.clone());
    let infra = AgentInfra {
        plugin_registry: Arc::new(plugins),
        storage: Some(Arc::new(storage)),
        event_fanout: Some(Arc::default()),
        session_mcp_attachment_source: None,
    };
    let profile = |model: &str| format!("[agent]\nprovider = 'chat'\nmodel = '{model}'\n");
    let catalog = LocalProfileCatalog::builder()
        .include_embedded_default(false)
        .include_default_user_dir(false)
        .embedded_config_toml("one", "One", None, profile("chat-one"))
        .embedded_config_toml("two", "Two", None, profile("chat-two"))
        .build();
    ServiceCatalog::new(vec![registration()])
        .unwrap()
        .run_configured(
            &infra,
            config.parse().unwrap(),
            WAIT,
            (),
            async |registry, _| {
                let profiles = AgentProfiles::new_with_global_services(
                    Arc::new(catalog),
                    "one",
                    infra.clone(),
                    registry.clone(),
                );
                let rig = Rig {
                    chat,
                    titles,
                    store,
                    registry,
                    profiles,
                    cwd: dir.to_path_buf(),
                };
                test(&rig).await;
                rig.profiles.concrete_manager().shutdown().await;
            },
            async |()| {},
        )
        .await;
}

struct Session {
    id: String,
    runtime: Arc<AgentRuntime>,
}

impl Rig {
    async fn session(&self, profile: &str) -> Session {
        let manager = self.profiles.concrete_manager();
        let runtime = manager.runtime_for_profile(profile).await.unwrap();
        let runtime = runtime.agent().handle();
        let request = NewSessionRequest::new(self.cwd.clone());
        let id = runtime.new_session(request).await.unwrap().session_id;
        Session {
            id: id.to_string(),
            runtime,
        }
    }

    /// Open a stored session again.
    async fn reopen(&self, id: &str) -> Session {
        let manager = self.profiles.concrete_manager();
        let runtime = manager.runtime_for_profile("one").await.unwrap();
        let runtime = runtime.agent().handle();
        let request = LoadSessionRequest::new(id.to_owned(), self.cwd.clone());
        runtime.load_session(request).await.unwrap();
        Session {
            id: id.to_owned(),
            runtime,
        }
    }

    /// A titled session on the paused clock.
    async fn paused(&self) -> Session {
        let session = self.session("one").await;
        session.prompt("A question").await.unwrap();
        self.titled(&session, "Default title").await;
        tokio::time::pause();
        session
    }

    /// Input tokens and unresolved attempts of `purpose`.
    async fn spend(&self, session: &Session, purpose: AttemptPurpose) -> (u64, u64) {
        let sink = &session.runtime.config.event_sink;
        let accounting = sink.session_accounting(&session.id).await.unwrap();
        let totals = accounting.read(|r| r.purpose(purpose));
        (totals.tokens.input, totals.unresolved_attempts.into())
    }

    async fn title(&self, session: &Session) -> SessionTitle {
        let title = self.store.get_session_title(&session.id).await.unwrap();
        title.unwrap()
    }

    /// Wait until the title of `session` is `expected`.
    async fn titled(&self, session: &Session, expected: &str) {
        let wait = async {
            while self.title(session).await.title.as_deref() != Some(expected) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        if tokio::time::timeout(WAIT, wait).await.is_err() {
            panic!("title is {:?}, not {expected:?}", self.title(session).await);
        }
    }

    /// Wait until the title model got `count` requests in total.
    async fn requested(&self, count: usize) {
        let wait = async {
            while self.titles.requests().len() < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(WAIT, wait)
            .await
            .expect("a title request");
    }

    async fn regenerate(&self, id: &str) -> Result<Value, CallError> {
        let input = json!({"sessionId": id});
        tokio::time::timeout(WAIT, self.registry.call(SERVICE, REGENERATE, input))
            .await
            .expect("regenerate answers")
    }
}

impl Session {
    async fn add(&self, rig: &Rig, message: AgentMessage) {
        let message = AgentMessage {
            session_id: self.id.clone(),
            ..message
        };
        rig.store.add_message(&self.id, message).await.unwrap();
    }

    async fn prompt(&self, text: &str) -> Result<(), String> {
        let request = PromptRequest::new(self.id.clone(), vec![ContentBlock::from(text)]);
        tokio::time::timeout(WAIT, self.runtime.prompt(request))
            .await
            .expect("the turn ends")
            .map(drop)
            .map_err(|error| error.to_string())
    }
}

fn failed(error: TitleError) -> Result<Value, CallError> {
    Err(CallError::Operation(error.into()))
}

#[tokio::test]
async fn profiles_share_one_title_model() {
    hosted(CONFIG, async |rig| {
        let (one, two) = (rig.session("one").await, rig.session("two").await);
        let mut events = one.runtime.subscribe_events();
        rig.titles.next(Ok(says("\"Größe der Bäume\"")));
        rig.chat.next(Ok(says("They are tall.")));
        one.prompt("How tall are trees?").await.unwrap();
        rig.titled(&one, "Größe der Bäume").await;
        rig.titles.next(Ok(says("Boats")));
        two.prompt("Tell me about boats").await.unwrap();
        rig.titled(&two, "Boats").await;
        assert_eq!(rig.title(&one).await.title.unwrap(), "Größe der Bäume");

        let requests = rig.titles.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].text.contains("How tall are trees?"));
        assert!(requests[0].text.contains("They are tall."));
        assert!(!requests[1].text.contains("trees"));
        assert!(requests.iter().all(|request| !request.tools));

        // One attempt per session, and its result reaches attached clients once.
        one.prompt("And bushes?").await.unwrap();
        let three = rig.session("one").await;
        three.prompt("Something else").await.unwrap();
        rig.titled(&three, "Default title").await;
        assert_eq!(rig.titles.requests().len(), 3);
        let mut published = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let AgentEventKind::SessionMetadataUpdated {
                title: Some(title), ..
            } = event.kind()
                && event.session_id() == one.id
            {
                published.push(title.clone().unwrap());
            }
        }
        assert_eq!(published, ["Größe der Bäume"]);

        // The session pays for it apart from its chat turns.
        let sink = &one.runtime.config.event_sink;
        let accounting = sink.session_accounting(&one.id).await.unwrap();
        let tokens = |purpose| accounting.read(|r| r.purpose(purpose).tokens.input);
        assert_eq!(tokens(AttemptPurpose::SessionTitle), u64::from(USAGE));
        assert_eq!(tokens(AttemptPurpose::MainResponse), 2 * u64::from(USAGE));
        for purpose in [AttemptPurpose::SessionTitle, AttemptPurpose::MainResponse] {
            let unresolved = accounting.read(|r| r.purpose(purpose).unresolved_attempts);
            assert_eq!(unresolved, 0);
        }
    })
    .await;
}

#[tokio::test]
async fn a_reloaded_profile_keeps_one_title_listener() {
    // Ends when no task can run, no database call is open and earlier timers,
    // such as the limit of a title request, have fired.
    let settle = async || {
        tokio::time::pause();
        tokio::time::sleep(Duration::from_secs(60)).await;
        tokio::time::resume();
    };
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("one.toml");
    let write_profile = |model: &str| {
        let profile = format!("[agent]\nprovider = 'chat'\nmodel = '{model}'\n");
        std::fs::write(&file, profile).unwrap();
    };
    write_profile("chat-before");
    let catalog = LocalProfileCatalog::builder()
        .include_embedded_default(false)
        .include_default_user_dir(false)
        .build()
        .with_explicit_profile_file("one", &file);
    let (plugins, _plugins_dir) = crate::test_utils::empty_plugin_registry().unwrap();
    let (chat, titles) = (Arc::new(Model::default()), Arc::new(Model::default()));
    plugins.register_static_as("chat", Arc::new(Factory(chat.clone())));
    plugins.register_static_as("titles", Arc::new(Factory(titles.clone())));
    let storage = SqliteStorage::connect(dir.path().join("sessions.db"))
        .await
        .unwrap();
    // Held to the end, so listeners only go away by unsubscribing.
    let fanout = Arc::new(crate::event_fanout::EventFanout::new());
    let infra = AgentInfra {
        plugin_registry: Arc::new(plugins),
        storage: Some(Arc::new(storage.clone())),
        event_fanout: Some(fanout.clone()),
        session_mcp_attachment_source: None,
    };
    let (rig, old, with_service) = ServiceCatalog::new(vec![registration()])
        .unwrap()
        .run_configured(
            &infra,
            CONFIG.parse().unwrap(),
            WAIT,
            (),
            async |registry, _| {
                assert_eq!(fanout.subscriber_count(), 1, "the service, before profiles");
                let profiles = AgentProfiles::new_with_global_services(
                    Arc::new(catalog),
                    "one",
                    infra.clone(),
                    registry.clone(),
                );
                let rig = Rig {
                    chat,
                    titles,
                    store: Arc::new(storage),
                    registry,
                    profiles,
                    cwd: dir.path().to_path_buf(),
                };
                let model = async |session: &Session| {
                    let config = rig.store.get_session_llm_config(&session.id).await;
                    config.unwrap().unwrap().model
                };
                let old = rig.session("one").await;
                rig.titles.next(Ok(says("Before the reload")));
                old.prompt("First question").await.unwrap();
                rig.titled(&old, "Before the reload").await;
                assert_eq!(model(&old).await, "chat-before");
                settle().await;
                // The service and what the live runtime itself listens with.
                let with_service = fanout.subscriber_count();

                write_profile("chat-after");
                let manager = rig.profiles.concrete_manager();
                manager.reload_profiles().await.unwrap();
                let new = rig.session("one").await;
                assert!(!Arc::ptr_eq(&old.runtime, &new.runtime));
                assert_eq!(model(&new).await, "chat-after");
                settle().await;
                assert_eq!(fanout.subscriber_count(), with_service);

                rig.titles.next(Ok(says("After the reload")));
                new.prompt("Second question").await.unwrap();
                rig.titled(&new, "After the reload").await;
                settle().await;
                let sent = rig.titles.requests();
                assert_eq!(sent.len(), 2, "one for each session");
                assert!(sent[1].text.contains("Second question"));
                assert_eq!(rig.spend(&new, TITLE).await, (u64::from(USAGE), 0));
                let title = rig.title(&new).await;
                assert_eq!(title.title.as_deref(), Some("After the reload"));
                assert!(!title.named && !title.automatic);
                assert_eq!(fanout.subscriber_count(), with_service);
                (rig, old, with_service)
            },
            async |()| {},
        )
        .await;

    // The service has stopped; the profile and its event stream are still live.
    assert_eq!(fanout.subscriber_count(), with_service - 1);
    let mut events = fanout.subscribe();
    let untitled = rig.session("one").await;
    untitled.prompt("Third question").await.unwrap();
    settle().await;
    let completed = std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
        event.session_id() == untitled.id
            && matches!(event.kind(), AgentEventKind::RunCompleted { outcome, .. } if outcome == "completed")
    });
    assert!(completed, "the turn was published");
    assert_eq!(rig.titles.requests().len(), 2);
    assert!(rig.title(&untitled).await.automatic);
    drop(events);

    // Without the runtimes nothing listens, though both are still referenced.
    rig.profiles.concrete_manager().shutdown().await;
    settle().await;
    assert_eq!(fanout.subscriber_count(), 0);
    drop((old, untitled));
}

#[tokio::test]
async fn manual_titles_win_over_a_pending_one() {
    hosted(CONFIG, async |rig| {
        let session = rig.session("one").await;
        let held = rig.titles.gate.write().await;
        session.prompt("First question").await.unwrap();
        rig.requested(1).await;
        // Chat goes on while the title is pending.
        session.prompt("Second question").await.unwrap();
        let name = |name: Option<&str>| {
            let name = name.map(str::to_owned);
            session.runtime.set_session_title(&session.id, name)
        };
        name(Some("Mine")).await.unwrap();
        drop(held);

        // The late automatic title is dropped; an explicit one stays below the name.
        rig.titles.next(Ok(says("Default title")));
        rig.titles.next(Ok(says("Generated")));
        let mut answer = rig.regenerate(&session.id).await.unwrap();
        if answer["generatedTitle"] == "Default title" {
            answer = rig.regenerate(&session.id).await.unwrap();
        }
        assert_eq!(answer["title"], "Mine");
        assert_eq!(answer["manualTitleKept"], true);
        let requests = rig.titles.requests().len();
        name(None).await.unwrap();
        assert_eq!(
            rig.title(&session).await.title,
            answer["generatedTitle"].as_str().map(str::to_owned)
        );
        assert_eq!(rig.titles.requests().len(), requests);

        // A reset or rename during a regeneration also wins.
        let before = rig.title(&session).await.title;
        for change in [Some("Mine again"), None] {
            let held = rig.titles.gate.write().await;
            let count = rig.titles.requests().len();
            let (result, ()) = tokio::join!(rig.regenerate(&session.id), async {
                rig.requested(count + 1).await;
                name(change).await.unwrap();
                drop(held);
            });
            assert_eq!(result, failed(TitleError::Conflict));
        }
        assert_eq!(rig.title(&session).await.title, before);
    })
    .await;
}

#[tokio::test]
async fn only_the_first_successful_turn_of_a_new_session_counts() {
    hosted(CONFIG, async |rig| {
        // A failed turn does not count; the next one is the first success.
        let session = rig.session("one").await;
        rig.chat
            .next(Err(LLMError::InvalidRequest("test failure".into())));
        session.prompt("Broken").await.unwrap_err();
        // A named session needs no title, also after a later reset.
        let named = rig.session("one").await;
        let name = |name| named.runtime.set_session_title(&named.id, name);
        name(Some("Named".into())).await.unwrap();
        named.prompt("Named question").await.unwrap();
        while rig.title(&named).await.automatic {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        name(None).await.unwrap();
        named.prompt("Another named question").await.unwrap();
        assert!(rig.titles.requests().is_empty());

        session.prompt("Working").await.unwrap();
        rig.titled(&session, "Default title").await;
        let requests = rig.titles.requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].text.contains("Working"));
        assert!(!requests[0].text.contains("Broken"));

        let parent = Some(session.id.clone());
        let child = rig
            .store
            .create_session(None, None, parent, Some(ForkOrigin::Delegation));
        let child = child.await.unwrap().public_id;
        let title = rig.store.get_session_title(&child).await.unwrap().unwrap();
        assert!(!title.automatic);
        assert_eq!(rig.store.claim_automatic_title(&child).await.unwrap(), None);
    })
    .await;

    for (origin, outcome, counts) in [
        ("interactive", "completed", true),
        ("interactive", "cancelled", false),
        ("interactive", "failed", false),
        ("interactive", "stopped", false),
        ("scheduled", "completed", false),
    ] {
        let mut turns = HashMap::new();
        let events = [
            json!({"type": "run_started", "data": {"run_id": "r", "origin": origin}}),
            json!({"type": "prompt_received", "data": {"content": "text", "message_id": "m"}}),
            json!({"type": "run_completed", "data": {"run_id": "r", "outcome": outcome}}),
        ];
        let finished: Vec<_> = events
            .into_iter()
            .filter_map(|event| {
                let event = serde_json::from_value(event).unwrap();
                finished_turn(&mut turns, "s", &event)
            })
            .collect();
        assert_eq!(finished.len(), usize::from(counts), "{origin} {outcome}");
    }
}

#[tokio::test]
async fn failed_attempts_are_not_repeated() {
    let dir = tempfile::tempdir().unwrap();
    let mut id = String::new();
    hosted_in(dir.path(), CONFIG, async |rig| {
        let session = rig.session("one").await;
        rig.titles
            .next(Err(LLMError::ProviderError("secret detail".into())));
        session.prompt("First question").await.unwrap();
        rig.requested(1).await;
        session.prompt("Second question").await.unwrap();
        id = session.id;
    })
    .await;
    // Nor after a restart.
    hosted_in(dir.path(), CONFIG, async |rig| {
        let title = rig.store.get_session_title(&id).await.unwrap().unwrap();
        assert_eq!(title.title.as_deref(), Some("First question"));
        assert!(!title.automatic);
        // An unopened session can still be regenerated, through its profile.
        rig.session("two").await;
        let answer = rig.regenerate(&id).await.unwrap();
        assert_eq!(answer["title"], "Default title");
        assert_eq!(answer["manualTitleKept"], false);
        assert!(rig.titles.requests()[0].text.contains("Second question"));
    })
    .await;
}

#[tokio::test]
async fn unusable_answers_keep_the_title_and_are_paid() {
    hosted(CONFIG, async |rig| {
        let session = rig.session("one").await;
        session.prompt("A question").await.unwrap();
        rig.titled(&session, "Default title").await;
        let long = "x".repeat(81);
        let unusable = [
            says("two\nlines"),
            says(&long),
            says("  "),
            says("\u{2028}split\u{2028}title"),
            ends("Cut of", FinishReason::Length),
        ];
        let attempts = unusable.len() as u64 + 1;
        for answer in unusable {
            rig.titles.next(Ok(answer));
            assert_eq!(
                rig.regenerate(&session.id).await,
                failed(TitleError::InvalidTitle)
            );
        }
        rig.titles
            .next(Err(LLMError::ProviderError("secret detail".into())));
        let error = rig.regenerate(&session.id).await.unwrap_err();
        assert!(!error.to_string().contains("secret detail"));
        assert_eq!(error, CallError::Operation(TitleError::Provider.into()));
        assert_eq!(rig.title(&session).await.title.unwrap(), "Default title");
        let sink = &session.runtime.config.event_sink;
        let accounting = sink.session_accounting(&session.id).await.unwrap();
        let tokens = accounting.read(|r| r.purpose(AttemptPurpose::SessionTitle).tokens.input);
        assert_eq!(tokens, attempts * u64::from(USAGE));

        for input in [
            json!({}),
            json!({"sessionId": " "}),
            json!({"sessionId": 3}),
        ] {
            let result = rig.registry.call(SERVICE, REGENERATE, input).await;
            assert_eq!(result, failed(TitleError::InvalidInput));
        }
        assert_eq!(
            rig.regenerate("missing").await,
            failed(TitleError::NotFound)
        );
        let empty = rig.session("one").await;
        assert_eq!(rig.regenerate(&empty.id).await, failed(TitleError::NoText));
        let remote = RemoteSessionBookmark {
            session_id: "remote".into(),
            node_id: "owner".into(),
            peer_label: "Owner".into(),
            cwd: None,
            created_at: 1,
            title: Some("Owner title".into()),
            fork_origin: None,
        };
        rig.store
            .save_remote_session_bookmark(&remote)
            .await
            .unwrap();
        assert_eq!(rig.regenerate("remote").await, failed(TitleError::Remote));
    })
    .await;
}

fn text(text: &str) -> Chunk {
    Ok(StreamChunk::Text(text.into()))
}

fn usage(input_tokens: u32) -> Chunk {
    Ok(StreamChunk::Usage(Usage {
        input_tokens,
        ..Usage::default()
    }))
}

fn done() -> Chunk {
    let finish_reason = FinishReason::Stop;
    Ok(StreamChunk::Done { finish_reason })
}

const TITLE: AttemptPurpose = AttemptPurpose::SessionTitle;
const NEVER: u64 = 3600;

#[tokio::test]
async fn one_deadline_covers_the_whole_request() {
    hosted(CONFIG, async |rig| {
        let session = rig.paused().await;
        // Together longer than the limit, though neither part is.
        *rig.titles.build_time.lock().unwrap() = Duration::from_secs(9);
        rig.titles.stream(vec![(9, text("Too late")), (0, done())]);
        let start = tokio::time::Instant::now();
        let result = rig.regenerate(&session.id).await;
        assert_eq!(result, failed(TitleError::Timeout));
        assert_eq!(start.elapsed().as_secs(), 15);

        // Waiting for usage ends there too, and does not lose the title.
        *rig.titles.build_time.lock().unwrap() = Duration::from_secs(9);
        let chunks = vec![(1, text("In time")), (0, done()), (NEVER, usage(9))];
        rig.titles.stream(chunks);
        let start = tokio::time::Instant::now();
        let answer = rig.regenerate(&session.id).await.unwrap();
        assert_eq!(answer["title"], "In time");
        assert_eq!(start.elapsed().as_secs(), 15);
    })
    .await;
}

#[tokio::test]
async fn usage_reported_late_or_before_a_failure_is_kept() {
    hosted(CONFIG, async |rig| {
        let session = rig.paused().await;
        let mut expected = u64::from(USAGE);
        let broken = || Err(LLMError::ProviderError("broken".into()));
        let cases = [
            // After the end of the answer, for a good and an unusable title.
            (vec![(0, text("Good")), (0, done()), (2, usage(100))], None),
            (
                vec![(0, text("two\nlines")), (0, done()), (2, usage(100))],
                Some(TitleError::InvalidTitle),
            ),
            // Before the stream fails, ends early or stops answering.
            (
                vec![(0, usage(100)), (0, text("Half")), (1, broken())],
                Some(TitleError::Provider),
            ),
            (
                vec![(0, usage(100)), (0, text("Half"))],
                Some(TitleError::Provider),
            ),
            (
                vec![(0, usage(100)), (0, text("Half")), (NEVER, done())],
                Some(TitleError::Timeout),
            ),
        ];
        for (chunks, error) in cases {
            rig.titles.stream(chunks);
            let result = rig.regenerate(&session.id).await;
            match error {
                None => assert_eq!(result.unwrap()["title"], "Good"),
                Some(error) => assert_eq!(result, failed(error)),
            }
            expected += 100;
            assert_eq!(rig.spend(&session, TITLE).await, (expected, 0));
        }
        assert_eq!(rig.title(&session).await.title.unwrap(), "Good");
    })
    .await;
}

#[tokio::test]
async fn only_new_sessions_get_the_automatic_attempt() {
    let off = [
        "",
        "[session_title]\nenable = false\n",
        "[session_title]\nprovider = 'titles'\n",
    ];
    for config in off {
        let dir = tempfile::tempdir().unwrap();
        let (mut old, mut failed_first, mut no_text) = Default::default();
        hosted_in(dir.path(), config, async |rig| {
            let session = rig.session("one").await;
            session.prompt("Old question").await.unwrap();
            old = session.id;
            let session = rig.session("one").await;
            rig.chat
                .next(Err(LLMError::InvalidRequest("test failure".into())));
            session.prompt("Broken question").await.unwrap_err();
            failed_first = session.id;
            let session = rig.session("one").await;
            session.prompt(" ").await.unwrap();
            no_text = session.id;
        })
        .await;
        hosted_in(dir.path(), CONFIG, async |rig| {
            let old = rig.reopen(&old).await;
            old.prompt("Continued question").await.unwrap();
            old.prompt("Continued again").await.unwrap();
            // Without an answered prompt to title, a session is still new.
            for (id, question) in [(&failed_first, "First answer"), (&no_text, "First words")] {
                let session = rig.reopen(id).await;
                session.prompt(question).await.unwrap();
                rig.titled(&session, "Default title").await;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            let sent: Vec<_> = rig.titles.requests();
            assert_eq!(sent.len(), 2, "{config:?}");
            assert!(sent[0].text.contains("First answer"));
            assert!(sent[1].text.contains("First words"));
            for hidden in ["Old question", "Broken question", "Continued"] {
                assert!(sent.iter().all(|request| !request.text.contains(hidden)));
            }
            let title = rig.title(&old).await.title;
            assert_eq!(title.as_deref(), Some("Old question"));
            let answer = rig.regenerate(&old.id).await.unwrap();
            assert_eq!(answer["title"], "Default title");
        })
        .await;
    }
}

#[tokio::test]
async fn steering_does_not_replace_the_opening_prompt() {
    hosted(CONFIG, async |rig| {
        let session = rig.session("one").await;
        let mut events = session.runtime.subscribe_events();
        let held = rig.chat.gate.write().await;
        let steer = async {
            let run_id = loop {
                let event = events.recv().await.unwrap();
                if let AgentEventKind::RunStarted { run_id, .. } = event.kind() {
                    break run_id.clone();
                }
            };
            while rig.chat.requests().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let endpoint = session.runtime.local_session_ref(&session.id).await;
            let input = vec![ContentBlock::from("Steered elsewhere")];
            endpoint
                .unwrap()
                .steer(session.id.clone(), run_id, input)
                .await
                .unwrap();
            drop(held);
        };
        let (answer, ()) = tokio::join!(session.prompt("Opening question"), steer);
        answer.unwrap();
        let chat = rig.chat.requests();
        assert!(chat.last().unwrap().text.contains("Steered elsewhere"));
        rig.titled(&session, "Default title").await;
        session.prompt("Next question").await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let sent = rig.titles.requests();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].text.contains("Opening question"));
        assert!(!sent[0].text.contains("Steered"));
        assert!(!sent[0].text.contains("Next"));
    })
    .await;
}

#[tokio::test]
async fn an_undone_first_turn_leaves_the_attempt_to_the_next_one() {
    hosted(CONFIG, async |rig| {
        let session = rig.session("one").await;
        let held = rig.chat.gate.write().await;
        // Stored while the turn still runs, so it is there when text is selected.
        let undo = async {
            while rig.chat.requests().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let history = rig.store.get_history(&session.id).await.unwrap();
            let prompt = history.iter().find(|m| m.role == ChatRole::User).unwrap();
            let undone = RevertState {
                public_id: "undo".into(),
                session_id: session.id.clone(),
                message_id: prompt.id.clone(),
                snapshot_id: "snapshot".into(),
                backend_id: "git".into(),
                workspace_root: None,
                restore_failed: false,
                created_at: time::OffsetDateTime::now_utc(),
            };
            let stored = rig.store.push_revert_state(&session.id, undone).await;
            stored.unwrap();
            drop(held);
        };
        let (answer, ()) = tokio::join!(session.prompt("Undone question"), undo);
        answer.unwrap();
        // The paused clock moves on only when no task or database call is left.
        tokio::time::pause();
        tokio::time::sleep(Duration::from_secs(60)).await;
        tokio::time::resume();
        assert!(rig.titles.requests().is_empty());
        assert!(rig.title(&session).await.automatic);

        session.prompt("Next question").await.unwrap();
        rig.titled(&session, "Default title").await;
        let sent = rig.titles.requests();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].text.contains("Next question"));
        assert!(!sent[0].text.contains("Undone question"));
    })
    .await;
}

#[tokio::test]
async fn compaction_hides_older_text_and_never_reveals_injected_text() {
    hosted(CONFIG, async |rig| {
        let session = rig.session("one").await;
        session.prompt("Before compaction").await.unwrap();
        rig.titled(&session, "Default title").await;
        let (request, summary) =
            SessionCompaction::create_compaction_messages(&session.id, "hidden summary", 10);
        session.add(rig, request).await;
        session.add(rig, summary).await;
        // As a run stores the report of a delegation it waited for.
        let content = "hidden wait report".into();
        let parts = vec![MessagePart::Text { content }];
        session
            .add(rig, message("report", ChatRole::User, parts))
            .await;
        let output = says("hidden answer to the report");
        let parts = vec![MessagePart::Output { output }];
        session
            .add(rig, message("answer", ChatRole::Assistant, parts))
            .await;
        let sent = rig.titles.requests().len();
        assert_eq!(
            rig.regenerate(&session.id).await,
            failed(TitleError::NoText)
        );
        assert_eq!(rig.titles.requests().len(), sent);

        session.prompt("After compaction").await.unwrap();
        rig.regenerate(&session.id).await.unwrap();
        let request = rig.titles.requests().pop().unwrap();
        assert!(request.text.contains("After compaction"));
        for hidden in ["hidden", "Before compaction"] {
            assert!(!request.text.contains(hidden), "{hidden}");
        }
    })
    .await;
}

#[tokio::test]
async fn sessions_older_than_prompt_parts_can_be_regenerated() {
    hosted(CONFIG, async |rig| {
        let session = rig.session("one").await;
        // Large enough to be stored outside the message row.
        let content = "ü".repeat(200_000);
        let parts = vec![MessagePart::Text { content }];
        session
            .add(rig, message("old", ChatRole::User, parts))
            .await;
        rig.regenerate(&session.id).await.unwrap();
        let text = &rig.titles.requests()[0].text;
        assert_eq!(text.matches('ü').count(), 4096);
    })
    .await;
}

#[tokio::test]
async fn effort_and_streaming_follow_the_title_provider() {
    let config = format!("{CONFIG}reasoning_effort = 'low'\n");
    hosted(&config, async |rig| {
        let session = rig.session("one").await;
        // Spend the automatic attempt, so that only the requests below are made.
        let attempt = rig.store.claim_automatic_title(&session.id).await;
        assert!(attempt.unwrap().is_some());
        session.prompt("A question").await.unwrap();
        let fallback = Some("A question".to_owned());
        assert_eq!(
            rig.regenerate(&session.id).await,
            failed(TitleError::Effort)
        );
        assert_eq!(rig.title(&session).await.title, fallback);
        assert!(rig.titles.requests().is_empty());

        let mut capabilities = ChatCapabilities::NONE;
        capabilities.streaming = true;
        capabilities.options.reasoning_effort = true;
        *rig.titles.capabilities.lock().unwrap() = Some(capabilities);
        rig.titles.next(Ok(says("Streamed title")));
        let answer = rig.regenerate(&session.id).await.unwrap();
        assert_eq!(answer["title"], "Streamed title");
        assert_eq!(
            rig.titles.requests()[0].options,
            GenerationOptions::NONE.with_reasoning_effort(ReasoningEffort::Low)
        );
        rig.titles.next(Ok(ends("Cut of", FinishReason::Length)));
        assert_eq!(
            rig.regenerate(&session.id).await,
            failed(TitleError::InvalidTitle)
        );
    })
    .await;
}

#[tokio::test]
async fn chat_works_without_a_usable_title_configuration() {
    let invalid = [
        "[session_title]\nprovider = 'titles'\n",
        "[session_title]\nprovider = 'titles'\nmodel = ' '\n",
        "[session_title]\nprovider = 'titles'\nmodel = 'm'\nenabled = false\n",
        "[session_title]\nprovider = 'titles'\nmodel = 'm'\nautomatic = true\n",
        "[session_title]\nprovider = 'titles'\nmodel = 'm'\nreasoning_effort = 'huge'\n",
    ];
    let off = ["", "[session_title]\nenable = false\nmodel = 3\n"];
    for config in invalid.into_iter().chain(off) {
        hosted(config, async |rig| {
            let session = rig.session("one").await;
            session.prompt("A question").await.unwrap();
            assert_eq!(
                rig.regenerate(&session.id).await,
                Err(CallError::Unavailable)
            );
            assert!(rig.title(&session).await.automatic);
            assert!(rig.titles.requests().is_empty());
        })
        .await;
    }
    let settings = "provider = 'p'\nmodel = 'm'\nenabled = false"
        .parse()
        .unwrap();
    let error = Settings::parse(settings).unwrap_err().to_string();
    assert!(error.contains("enable = false"), "{error}");
    // A provider that does not exist fails the request, not the start.
    hosted(&CONFIG.replace("titles", "absent"), async |rig| {
        let session = rig.session("one").await;
        session.prompt("A question").await.unwrap();
        assert_eq!(
            rig.regenerate(&session.id).await,
            failed(TitleError::Provider)
        );
    })
    .await;
}

#[tokio::test]
async fn stored_text_is_bounded() {
    hosted(CONFIG, async |rig| {
        let session = rig.session("one").await;
        // Large enough to be stored outside the message row.
        session.prompt(&"ü".repeat(200_000)).await.unwrap();
        rig.titled(&session, "Default title").await;
        let text = &rig.titles.requests()[0].text;
        assert_eq!(text.matches('ü').count(), 4096);
    })
    .await;
}

fn message(id: &str, role: ChatRole, parts: Vec<MessagePart>) -> AgentMessage {
    let mut message = AgentMessage::new("s".into(), role);
    message.id = id.into();
    message.parts = parts;
    message
}

#[test]
fn only_visible_recent_text_is_selected() {
    let prompt = |id: &str| {
        let blocks = vec![
            ContentBlock::from(format!("ask {id}")),
            serde_json::from_value(
                json!({"type": "image", "data": "aW1n", "mimeType": "image/png"}),
            )
            .unwrap(),
        ];
        let hook = MessagePart::HookContext {
            event_name: "hook".into(),
            handler_id: "hook".into(),
            tool_use_id: None,
            content: "hidden hook".into(),
        };
        message(
            id,
            ChatRole::User,
            vec![MessagePart::Prompt { blocks }, hook],
        )
    };
    let reply = |text: &str| {
        let output = ChatOutput::from_projections(
            Some("hidden reasoning".into()),
            Some(text.into()),
            None,
            None,
            Some(FinishReason::Stop),
        );
        message(
            "reply",
            ChatRole::Assistant,
            vec![MessagePart::Output { output }],
        )
    };
    let injected = || {
        let content = "hidden wait result".into();
        message(
            "injected",
            ChatRole::User,
            vec![MessagePart::Text { content }],
        )
    };
    let unfinished = {
        let output = ends("hidden unfinished", FinishReason::ToolCalls);
        message(
            "tools",
            ChatRole::Assistant,
            vec![MessagePart::Output { output }],
        )
    };
    let history = [
        prompt("1"),
        reply("one"),
        prompt("2"),
        reply("two"),
        prompt("3"),
        unfinished,
        injected(),
        reply("three"),
        prompt("4"),
    ];
    let user = |text: &str| (ChatRole::User, text.to_owned());
    let assistant = |text: &str| (ChatRole::Assistant, text.to_owned());
    assert_eq!(
        text::recent(history.to_vec(), None),
        [
            user("ask 2"),
            assistant("two"),
            user("ask 3"),
            assistant("three"),
            user("ask 4")
        ]
    );
    assert_eq!(
        text::recent(history.to_vec(), Some("3")),
        [
            user("ask 1"),
            assistant("one"),
            user("ask 2"),
            assistant("two")
        ]
    );
    assert_eq!(
        text::of_turn(&history, "3"),
        [user("ask 3"), assistant("three")]
    );
    assert!(text::of_turn(&history, "gone").is_empty());
    // Sessions older than prompt parts hold prompts as plain text.
    assert_eq!(
        text::recent(vec![injected()], None),
        [user("hidden wait result")]
    );
}
