use super::*;
use crate::agent::AgentConfigBuilder;
use crate::config::SessionTitleConfig;
use crate::session::sqlite_storage::SqliteStorage;
use crate::session::store::{SessionExecutionConfig, SessionStore};
use crate::test_utils::helpers::mock_plugin_registry_for;
use async_trait::async_trait;
use querymt::chat::{ChatCapabilities, ChatProvider, GenerationOptionSupport, ToolResultPart};
use querymt::completion::{CompletionProvider, CompletionRequest, CompletionResponse};
use querymt::embedding::EmbeddingProvider;
use querymt::plugin::{Fut, LLMProviderFactory};
use querymt::{LLMParams, LLMProvider, Usage};
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_core::model::{AgentMessage, MessagePart, NoticeSource};
use querymt_agent_core::protocol::{ContentBlock, ImageContent, TextContent};
use querymt_agent_core::session::domain::{IntentSnapshot, RevertState};
use querymt_agent_services::accounting::ScopeTotals;

#[derive(Clone)]
struct FakeTitleModel {
    calls: Arc<Mutex<Vec<ChatMessage>>>,
    reply: Option<ChatOutput>,
    /// Whether the provider advertises a per-request output cap.
    per_request_cap: bool,
    /// The `max_tokens` of every config the factory built a provider from.
    configured_caps: Arc<Mutex<Vec<Option<u64>>>>,
}

#[async_trait]
impl ChatProvider for FakeTitleModel {
    fn capabilities(&self) -> ChatCapabilities {
        ChatCapabilities::NONE.with_options(GenerationOptionSupport {
            max_tokens: self.per_request_cap,
            reasoning_effort: false,
        })
    }

    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        assert!(call.tools.is_none());
        assert_eq!(call.options.max_tokens.is_some(), self.per_request_cap);
        self.calls.lock().unwrap().extend_from_slice(call.messages);
        match &self.reply {
            Some(reply) => Ok(reply.clone()),
            None => std::future::pending().await,
        }
    }
}

#[async_trait]
impl CompletionProvider for FakeTitleModel {
    async fn complete(&self, _: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
        unreachable!()
    }
}

#[async_trait]
impl EmbeddingProvider for FakeTitleModel {
    async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        unreachable!()
    }
}

impl LLMProvider for FakeTitleModel {}

impl LLMProviderFactory for FakeTitleModel {
    fn name(&self) -> &str {
        "mock"
    }
    fn config_schema(&self) -> String {
        r#"{"type":"object","properties":{"model":{"type":"string"},"max_tokens":{"type":"integer"}}}"#.into()
    }
    fn from_config(&self, config: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        let config: serde_json::Value = serde_json::from_str(config)?;
        self.configured_caps
            .lock()
            .unwrap()
            .push(config["max_tokens"].as_u64());
        Ok(Box::new(self.clone()))
    }
    fn list_models<'a>(&'a self, _: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        unreachable!()
    }
}

struct Fixture {
    config: AgentConfig,
    store: Arc<dyn SessionStore>,
    id: String,
    calls: Arc<Mutex<Vec<ChatMessage>>>,
    configured_caps: Arc<Mutex<Vec<Option<u64>>>>,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new(reply: Option<ChatOutput>) -> Self {
        Self::with_per_request_cap(reply, true).await
    }

    async fn with_per_request_cap(reply: Option<ChatOutput>, per_request_cap: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let calls = Arc::default();
        let configured_caps = Arc::default();
        let registry = mock_plugin_registry_for(
            dir.path(),
            Arc::new(FakeTitleModel {
                calls: Arc::clone(&calls),
                reply,
                per_request_cap,
                configured_caps: Arc::clone(&configured_caps),
            }),
        )
        .unwrap();
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let config = AgentConfigBuilder::new(
            Arc::new(registry),
            storage,
            LLMParams::new()
                .provider("unused-chat")
                .model("unused-chat"),
        )
        .with_session_title(Some(SessionTitleConfig {
            provider: "mock".into(),
            model: "title-model".into(),
            reasoning_effort: None,
            automatic: true,
        }))
        .build();
        let session = config
            .provider
            .create_session(None, None, &SessionExecutionConfig::default())
            .await
            .unwrap();
        let id = session.session().public_id.clone();
        let store = config.provider.history_store();
        Self {
            config,
            store,
            id,
            calls,
            configured_caps,
            _dir: dir,
        }
    }

    async fn message(&self, role: ChatRole, parts: Vec<MessagePart>) -> String {
        let mut message = AgentMessage::new(self.id.clone(), role);
        let id = message.id.clone();
        message.parts = parts;
        self.store.add_message(&self.id, message).await.unwrap();
        id
    }

    async fn prompt(&self, text: &str) -> String {
        self.message(
            ChatRole::User,
            vec![MessagePart::Prompt {
                blocks: vec![ContentBlock::Text(TextContent::new(text))],
            }],
        )
        .await
    }

    async fn generate(&self) -> Result<String, TitleError> {
        TitleJob::try_start(&self.config, &self.id)?
            .generate_from_recent_history(&self.config)
            .await
    }
}

fn answer(text: &str) -> ChatOutput {
    ChatOutput::from_projections(
        None,
        Some(text.into()),
        None,
        None,
        Some(FinishReason::Stop),
    )
}

#[tokio::test]
async fn regeneration_sends_only_bounded_visible_text() {
    let mut reply = answer(" \"A short");
    let ChatOutputItem::Message(message) = &mut reply.items[0] else {
        unreachable!();
    };
    message.parts.push(ChatMessagePart::Text {
        text: " title\" ".into(),
        annotations: Vec::new(),
        extensions: Default::default(),
    });
    let f = Fixture::new(Some(reply)).await;
    for _ in 0..140 {
        f.prompt("ancient prompt").await;
    }
    f.prompt("fourth turn is not included").await;
    f.prompt("third turn is visible").await;
    f.prompt("second turn is visible").await;
    let unicode = "\u{1f642}".repeat(4030);
    f.message(
        ChatRole::User,
        vec![MessagePart::Prompt {
            blocks: vec![
                ContentBlock::Text(TextContent::new("direct user text")),
                ContentBlock::Image(ImageContent::new("image-bytes", "image/png")),
                ContentBlock::Text(TextContent::new(unicode)),
            ],
        }],
    )
    .await;
    f.message(
        ChatRole::User,
        vec![MessagePart::ToolResult {
            call_id: "mcp-call".into(),
            content: vec![ToolResultPart::text("tool bytes")],
            is_error: false,
            tool_name: None,
            tool_arguments: None,
            compacted_at: None,
        }],
    )
    .await;
    // A delegation wait result is stored as plain user text inside the turn.
    f.message(
        ChatRole::User,
        vec![MessagePart::Text {
            content: "Delegation batch completed with injected outcomes".into(),
        }],
    )
    .await;
    f.message(
        ChatRole::Assistant,
        vec![MessagePart::Output {
            output: ChatOutput::from_projections(
                Some("only reasoning".into()),
                Some("final reply".into()),
                None,
                None,
                Some(FinishReason::Stop),
            ),
        }],
    )
    .await;
    let undone = f.prompt("undone text").await;
    f.store
        .push_revert_state(
            &f.id,
            RevertState {
                public_id: uuid::Uuid::new_v4().to_string(),
                session_id: f.id.clone(),
                message_id: undone,
                snapshot_id: "unused".to_string().into(),
                backend_id: "git".into(),
                workspace_root: None,
                restore_failed: false,
                created_at: time::OffsetDateTime::now_utc(),
            },
        )
        .await
        .unwrap();
    let before = f.store.get_history(&f.id).await.unwrap();
    let session = f.store.get_session(&f.id).await.unwrap().unwrap();
    let intent = Some(
        f.store
            .create_and_set_current_intent_snapshot(
                &f.id,
                IntentSnapshot {
                    id: 0,
                    session_id: session.id,
                    task_id: None,
                    summary: "Existing planning intent".into(),
                    constraints: None,
                    next_step_hint: None,
                    revision: 1,
                    source: "user".into(),
                    source_ref: None,
                    created_at: time::OffsetDateTime::now_utc(),
                },
            )
            .await
            .unwrap(),
    );
    assert_eq!(f.generate().await.unwrap(), "A short title");
    // The config-level cap is set even where the per-request cap is advertised.
    assert_eq!(
        *f.configured_caps.lock().unwrap(),
        [Some(u64::from(CONFIG_MAX_TOKENS))]
    );
    let captured = f.calls.lock().unwrap()[0].text();
    let (_, json) = captured.split_once('\n').unwrap();
    let text: Vec<(ChatRole, String)> = serde_json::from_str(json).unwrap();
    for included in ["direct user text", "final reply", "second turn is visible"] {
        assert!(
            text.iter().any(|(_, text)| text.contains(included)),
            "missing {included}"
        );
    }
    for excluded in [
        "ancient prompt",
        "fourth turn",
        "image-bytes",
        "tool bytes",
        "only reasoning",
        "injected outcomes",
        "Existing planning intent",
        "undone text",
    ] {
        assert!(!captured.contains(excluded), "leaked {excluded}");
    }
    assert!(
        text.iter()
            .map(|(_, text)| text.chars().count())
            .sum::<usize>()
            <= 4096
    );
    assert_eq!(
        serde_json::to_value(f.store.get_history(&f.id).await.unwrap()).unwrap(),
        serde_json::to_value(before).unwrap()
    );
    assert_eq!(
        serde_json::to_value(f.store.get_current_intent_snapshot(&f.id).await.unwrap()).unwrap(),
        serde_json::to_value(intent).unwrap()
    );
}

#[tokio::test]
async fn unusable_or_unavailable_generation_leaves_the_title_intact() {
    let mut f = Fixture::new(None).await;
    f.store
        .set_manual_session_title(&f.id, Some("Keep this".into()))
        .await
        .unwrap();
    f.message(
        ChatRole::User,
        vec![MessagePart::Notice {
            source: NoticeSource::ProgressReview,
            content: "Injected text".into(),
        }],
    )
    .await;
    assert_eq!(f.generate().await, Err(TitleError::NoContext));
    f.prompt("Name this session").await;
    f.config.session_title.as_mut().unwrap().provider = "missing-provider".into();
    assert_eq!(f.generate().await, Err(TitleError::Provider));
    f.config.session_title.as_mut().unwrap().provider = "mock".into();
    let calls = f.calls.clone();
    let request = tokio::spawn(async move {
        let result = f.generate().await;
        (f, result)
    });
    // Pause only after SQLite and accounting have allowed the provider call to start.
    tokio::time::timeout(Duration::from_secs(5), async {
        while calls.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the fake provider was not called");
    tokio::time::pause();
    tokio::time::advance(DEADLINE).await;
    let (f, result) = request.await.unwrap();
    tokio::time::resume();
    assert_eq!(result, Err(TitleError::Timeout));
    let title = f
        .store
        .get_session_title_state(&f.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(title.title.as_deref(), Some("Keep this"));
    let events = f
        .config
        .event_sink
        .journal()
        .load_session_stream(&f.id, None, None)
        .await
        .unwrap();
    assert!(
        !events
            .iter()
            .any(|e| matches!(&e.kind, AgentEventKind::SessionMetadataUpdated { .. }))
    );
}

#[tokio::test]
async fn rejected_model_result_still_accounts_for_usage() {
    let mut reply = answer("not\na title");
    reply.usage = Some(Usage {
        input_tokens: 10,
        output_tokens: 5,
        ..Usage::default()
    });
    // A provider without a per-request output cap is bounded by its build config.
    let f = Fixture::with_per_request_cap(Some(reply), false).await;
    // Sessions stored before prompt parts existed carry their prompts as plain text.
    f.message(
        ChatRole::User,
        vec![MessagePart::Text {
            content: "Legacy user prompt".into(),
        }],
    )
    .await;
    assert_eq!(f.generate().await, Err(TitleError::InvalidResult));
    assert_eq!(f.calls.lock().unwrap().len(), 1);
    assert_eq!(
        *f.configured_caps.lock().unwrap(),
        [Some(u64::from(CONFIG_MAX_TOKENS))]
    );
    let accounting = f.config.event_sink.session_accounting(&f.id).await.unwrap();
    accounting.read(|r| {
        assert_eq!(r.attempt_count(), 1);
        assert!(r.unresolved().is_empty());
        assert_eq!(r.purpose(AttemptPurpose::SessionTitle).tokens.output, 5);
        assert_eq!(
            r.purpose(AttemptPurpose::MainResponse),
            ScopeTotals::default()
        );
    });
    let events = f
        .config
        .event_sink
        .journal()
        .load_session_stream(&f.id, None, None)
        .await
        .unwrap();
    assert!(events.iter().any(|e| matches!(&e.kind, AgentEventKind::LlmAttemptSettled { settlement } if settlement.attempt.purpose == AttemptPurpose::SessionTitle)));
    assert!(!events.iter().any(|e| matches!(
        &e.kind,
        AgentEventKind::LlmRequestEnd { .. } | AgentEventKind::SessionMetadataUpdated { .. }
    )));
}
