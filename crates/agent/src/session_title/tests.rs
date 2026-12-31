use super::*;
use crate::acp::protocol::{NewSessionRequest, PromptRequest};
use crate::api::{AgentInfra, AgentProfiles};
use crate::global_services::{CallError, ServiceCatalog, ServiceRegistry};
use crate::profiles::LocalProfileCatalog;
use crate::send_agent::SendAgent as _;
use crate::session::sqlite_storage::SqliteStorage;
use querymt::chat::{
    ChatCall, ChatCapabilities, ChatOutput, ChatProvider, ChatRole, ChatStream, FinishReason,
    GenerationOptions, StreamChunk, Tool,
};
use querymt::error::LLMError;
use querymt::plugin::{Fut, LLMProviderFactory};
use querymt::{LLMProvider, Usage};
use querymt_agent_core::model::{AgentMessage, MessagePart};
use querymt_agent_core::protocol::ContentBlock;
use querymt_agent_core::session::domain::ForkOrigin;
use querymt_agent_core::session::store::RemoteSessionBookmark;
use querymt_agent_services::accounting::AttemptPurpose;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::RwLock;

const WAIT: Duration = Duration::from_secs(20);
const CONFIG: &str = "[session_title]\nprovider = 'titles'\nmodel = 'title-model'\n";
const USAGE: u32 = 7;

/// A provider that records its requests and gives scripted answers.
#[derive(Default)]
struct Model {
    requests: Mutex<Vec<Request>>,
    /// Answers of the next requests; afterwards every answer is `Default title`.
    answers: Mutex<VecDeque<Result<ChatOutput, LLMError>>>,
    /// Held for writing, it keeps requests waiting.
    gate: RwLock<()>,
    capabilities: Mutex<Option<ChatCapabilities>>,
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

#[tokio::test]
async fn slow_title_model_times_out() {
    hosted(CONFIG, async |rig| {
        let session = rig.session("one").await;
        session.prompt("A question").await.unwrap();
        rig.titled(&session, "Default title").await;
        let _held = rig.titles.gate.write().await;
        let start = std::time::Instant::now();
        assert_eq!(
            rig.regenerate(&session.id).await,
            failed(TitleError::Timeout)
        );
        assert!(start.elapsed() >= Duration::from_secs(15));
    })
    .await;
}

#[tokio::test]
async fn effort_and_streaming_follow_the_title_provider() {
    let config = format!("{CONFIG}reasoning_effort = 'low'\n");
    hosted(&config, async |rig| {
        let session = rig.session("one").await;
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
        text::recent(&history, None),
        [
            user("ask 2"),
            assistant("two"),
            user("ask 3"),
            assistant("three"),
            user("ask 4")
        ]
    );
    assert_eq!(
        text::recent(&history, Some("3")),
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
        text::recent(&[injected()], None),
        [user("hidden wait result")]
    );
}
