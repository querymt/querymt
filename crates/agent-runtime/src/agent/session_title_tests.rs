use super::*;
use crate::acp::protocol::{ExtRequest, PromptRequest, PromptResponse, StopReason};
use crate::acp::stdio::call_ext_method;
use crate::agent::core::{McpToolState, SessionRuntime};
use crate::agent::messages::{
    Cancel, GetReasoningEffort, Prompt, ScheduledPrompt, SetReasoningEffort,
};
use crate::agent::session_actor::SessionActor;
use crate::agent::{AgentConfigBuilder, LocalAgentHandle};
use crate::config::SessionTitleConfig;
use crate::session::backend::StorageBackend;
use crate::session::provider::SessionProvider;
use crate::session::sqlite_storage::SqliteStorage;
use crate::session::store::{SessionExecutionConfig, SessionStore};
use async_trait::async_trait;
use kameo::actor::{ActorRef, Spawn};
use querymt::chat::ReasoningEffort;
use querymt::chat::{ChatCapabilities, ChatProvider, GenerationOptionSupport, ToolResultPart};
use querymt::completion::{CompletionProvider, CompletionRequest, CompletionResponse};
use querymt::embedding::EmbeddingProvider;
use querymt::plugin::host::{PluginRegistry, ProviderBinding, ProviderResolver};
use querymt::plugin::{Fut, LLMProviderFactory};
use querymt::{LLMParams, LLMProvider, Usage};
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_core::model::{AgentMessage, MessagePart, NoticeSource};
use querymt_agent_core::protocol::{ContentBlock, ImageContent, TextContent};
use querymt_agent_core::session::domain::{IntentSnapshot, RevertState};
use querymt_agent_services::accounting::ScopeTotals;
use serde_json::{Value, json};
use tokio::sync::{Barrier, Notify};

#[derive(Default)]
struct EffortProbe {
    supported: bool,
    reject: bool,
    title_default: Option<ReasoningEffort>,
    chat: Vec<Option<ReasoningEffort>>,
    title: Vec<(Option<ReasoningEffort>, Option<ReasoningEffort>)>,
}

#[derive(Clone)]
struct FakeTitleModel {
    calls: Arc<Mutex<Vec<ChatMessage>>>,
    reply: Option<ChatOutput>,
    /// Whether the provider advertises a per-request output cap.
    per_request_cap: bool,
    /// The `max_tokens` of every config the factory built a provider from.
    configured_caps: Arc<Mutex<Vec<Option<u64>>>>,
    title_gate: Option<Arc<Barrier>>,
    started: Arc<Notify>,
    is_chat: bool,
    configured_effort: Option<ReasoningEffort>,
    effort: Arc<Mutex<EffortProbe>>,
}

#[async_trait]
impl ChatProvider for FakeTitleModel {
    fn capabilities(&self) -> ChatCapabilities {
        ChatCapabilities::NONE.with_options(GenerationOptionSupport {
            max_tokens: self.per_request_cap,
            reasoning_effort: self.is_chat || self.effort.lock().unwrap().supported,
        })
    }

    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        if self.is_chat {
            self.effort
                .lock()
                .unwrap()
                .chat
                .push(call.options.reasoning_effort.or(self.configured_effort));
            let mut reply = answer("Final chat answer");
            reply.usage = Some(Usage {
                input_tokens: 10,
                output_tokens: 5,
                ..Usage::default()
            });
            return Ok(reply);
        }
        assert!(call.tools.is_none());
        assert_eq!(call.options.max_tokens.is_some(), self.per_request_cap);
        self.calls.lock().unwrap().extend_from_slice(call.messages);
        let rejected = {
            let mut effort = self.effort.lock().unwrap();
            let requested = call.options.reasoning_effort;
            let effective = requested.or(effort.title_default);
            effort.title.push((requested, effective));
            requested.is_some() && effort.reject
        };
        self.started.notify_one();
        if rejected {
            return Err(LLMError::InvalidRequest(
                "mock rejects the requested effort".into(),
            ));
        }
        if let Some(gate) = &self.title_gate {
            gate.wait().await;
        }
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

struct FakeProviderResolver(FakeTitleModel);

#[async_trait]
impl ProviderResolver for FakeProviderResolver {
    async fn resolve(&self, logical_name: &str) -> Result<ProviderBinding, LLMError> {
        let mut factory = self.0.clone();
        factory.is_chat = match logical_name {
            "mock" => true,
            "title-provider" => false,
            _ => {
                return Err(LLMError::InvalidRequest(format!(
                    "Unknown provider: {logical_name}"
                )));
            }
        };
        Ok(ProviderBinding {
            logical_name: logical_name.into(),
            factory: Arc::new(factory),
            static_config: json!({}),
            implementation_id: None,
        })
    }
}

impl LLMProviderFactory for FakeTitleModel {
    fn name(&self) -> &str {
        if self.is_chat {
            "mock"
        } else {
            "title-provider"
        }
    }
    fn config_schema(&self) -> String {
        r#"{"type":"object","properties":{"model":{"type":"string"},"max_tokens":{"type":"integer"},"reasoning_effort":{"type":"string"}}}"#.into()
    }
    fn from_config(&self, config: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        let config: serde_json::Value = serde_json::from_str(config)?;
        let mut model = self.clone();
        if model.is_chat {
            assert_eq!(config["model"], "chat-model");
            model.configured_effort = serde_json::from_value(config["reasoning_effort"].clone())?;
            return Ok(Box::new(model));
        }
        assert_eq!(config["model"], "title-model");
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
    dir: tempfile::TempDir,
    started: Arc<Notify>,
    effort: Arc<Mutex<EffortProbe>>,
}

impl Fixture {
    async fn new(reply: Option<ChatOutput>) -> Self {
        Self::with_per_request_cap(reply, true).await
    }

    async fn with_per_request_cap(reply: Option<ChatOutput>, per_request_cap: bool) -> Self {
        Self::open(
            tempfile::tempdir().unwrap(),
            None,
            reply,
            per_request_cap,
            None,
        )
        .await
    }

    async fn open(
        dir: tempfile::TempDir,
        id: Option<String>,
        reply: Option<ChatOutput>,
        per_request_cap: bool,
        title_gate: Option<Arc<Barrier>>,
    ) -> Self {
        let calls = Arc::default();
        let started = Arc::new(Notify::new());
        let configured_caps = Arc::default();
        let effort = Arc::default();
        let resolver = FakeProviderResolver(FakeTitleModel {
            calls: Arc::clone(&calls),
            reply,
            per_request_cap,
            configured_caps: Arc::clone(&configured_caps),
            is_chat: false,
            configured_effort: None,
            title_gate,
            started: started.clone(),
            effort: Arc::clone(&effort),
        });
        let storage = Arc::new(
            SqliteStorage::connect(dir.path().join("sessions.db"))
                .await
                .unwrap()
                .with_run_lease_root(dir.path().join("leases")),
        );
        let provider = SessionProvider::new(
            Arc::new(PluginRegistry::empty()),
            storage.session_store(),
            LLMParams::new().provider("mock").model("chat-model"),
        )
        .with_provider_resolver(Arc::new(resolver));
        let config = AgentConfigBuilder::from_provider(
            storage.clone(),
            Arc::new(provider),
            storage.event_journal(),
        )
        .with_session_title(Some(
            toml::from_str::<SessionTitleConfig>(
                "provider = 'title-provider'\nmodel = 'title-model'",
            )
            .unwrap(),
        ))
        .build();
        let id = if let Some(id) = id {
            id
        } else {
            config
                .provider
                .create_session(None, None, &SessionExecutionConfig::default())
                .await
                .unwrap()
                .session()
                .public_id
                .clone()
        };
        let store = config.provider.history_store();
        Self {
            config,
            store,
            id,
            calls,
            configured_caps,
            dir,
            started,
            effort,
        }
    }

    fn actor(&self, id: &str) -> (ActorRef<SessionActor>, Arc<SessionRuntime>) {
        let runtime = SessionRuntime::new(None, Default::default(), McpToolState::empty());
        let actor = SessionActor::spawn(SessionActor::new(
            Arc::new(self.config.clone()),
            id.to_owned(),
            runtime.clone(),
        ));
        (actor, runtime)
    }

    async fn title(&self, id: &str) -> Option<String> {
        self.store
            .get_session_title_state(id)
            .await
            .unwrap()
            .unwrap()
            .title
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

fn text_prompt(id: &str, text: &str) -> Prompt {
    Prompt::new(PromptRequest::new(
        id.to_owned(),
        vec![ContentBlock::Text(TextContent::new(text))],
    ))
}

async fn run_prompt(actor: &ActorRef<SessionActor>, prompt: Prompt) -> PromptResponse {
    tokio::time::timeout(Duration::from_secs(5), actor.ask(prompt))
        .await
        .expect("chat must complete independently of title work")
        .unwrap()
}

async fn wait_for_title_job(id: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while SESSIONS.lock().unwrap().contains(id) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

// A prompt reply is sent before PromptFinished, which is itself persisted by the actor.
async fn wait_idle(actor: &ActorRef<SessionActor>) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = actor
                .ask(crate::agent::messages::GetRuntimeStatus)
                .await
                .unwrap();
            if status.active_run_id.is_none() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn first_eligible_turn_gets_a_title_without_delaying_chat() {
    let gate = Arc::new(Barrier::new(2));
    let f = Fixture::open(
        tempfile::tempdir().unwrap(),
        None,
        Some(answer("Generated title")),
        true,
        Some(gate.clone()),
    )
    .await;
    let (actor, _) = f.actor(&f.id);
    let mut events = f.config.subscribe_events();
    assert_eq!(
        run_prompt(&actor, text_prompt(&f.id, "First question"))
            .await
            .stop_reason,
        StopReason::EndTurn
    );
    tokio::time::timeout(Duration::from_secs(5), f.started.notified())
        .await
        .unwrap();
    assert_eq!(
        run_prompt(&actor, text_prompt(&f.id, "Second question"))
            .await
            .stop_reason,
        StopReason::EndTurn
    );
    wait_idle(&actor).await;
    {
        let calls = f.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let text = calls[0].text();
        assert!(text.contains("First question") && text.contains("Final chat answer"));
        assert!(!text.contains("Second question"));
    }
    assert_eq!(f.title(&f.id).await.as_deref(), Some("First question"));
    let before = f
        .store
        .get_session_title_state(&f.id)
        .await
        .unwrap()
        .unwrap();
    gate.wait().await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let AgentEventKind::SessionMetadataUpdated {
                title: Some(title),
                updated_at,
            } = events.recv().await.unwrap().kind()
            {
                assert_eq!(title.as_deref(), Some("Generated title"));
                assert!(updated_at.is_none());
                break;
            }
        }
    })
    .await
    .unwrap();
    let after = f
        .store
        .get_session_title_state(&f.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.title.as_deref(), Some("Generated title"));
    assert_eq!(after.updated_at, before.updated_at);

    let events = f
        .config
        .event_sink
        .journal()
        .load_session_stream(&f.id, None, None)
        .await
        .unwrap();
    let cycles: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.kind {
            AgentEventKind::LlmAttemptSettled { settlement } => Some((
                settlement.attempt.purpose,
                settlement.attempt.cycle_id.as_str(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(cycles.len(), 3);
    assert_eq!(cycles[0].0, AttemptPurpose::MainResponse);
    assert_eq!(cycles[1].0, AttemptPurpose::MainResponse);
    assert_eq!(cycles[2], (AttemptPurpose::SessionTitle, cycles[0].1));
    assert_ne!(cycles[2].1, cycles[1].1);
}

#[tokio::test]
async fn ineligible_activity_does_not_trigger_generation() {
    use querymt_agent_core::session::domain::{Task, TaskKind, TaskStatus};

    let f = Fixture::new(Some(answer("Unexpected title"))).await;
    let (actor, runtime) = f.actor(&f.id);
    // Native maintenance on an empty session completes without calling chat.
    assert_eq!(
        run_prompt(&actor, text_prompt(&f.id, "/compact"))
            .await
            .stop_reason,
        StopReason::EndTurn
    );
    wait_idle(&actor).await;
    let mut registry = crate::slash_commands::SlashCommandRegistry::new();
    registry.register(crate::slash_commands::SlashCommand {
        name: "explain".into(),
        source: crate::slash_commands::SlashCommandSource::Project(f.dir.path().to_path_buf()),
        path: f.dir.path().join("explain.md"),
        description: "Explain a topic".into(),
        argument_hint: None,
        tags: Vec::new(),
        template: "Explain $ARGUMENTS".into(),
        script: None,
        requires_script: false,
        arguments: None,
    });
    f.config.slash_command_registry.store(Arc::new(registry));
    assert_eq!(
        run_prompt(&actor, text_prompt(&f.id, "/explain closures"))
            .await
            .stop_reason,
        StopReason::EndTurn
    );
    wait_idle(&actor).await;
    assert_eq!(
        run_prompt(&actor, text_prompt(&f.id, "   "))
            .await
            .stop_reason,
        StopReason::EndTurn
    );
    wait_idle(&actor).await;

    let permit = runtime.execution_permit.acquire().await.unwrap();
    let mut events = f.config.subscribe_events();
    let cancelled = tokio::spawn({
        let actor = actor.clone();
        let prompt = text_prompt(&f.id, "Cancelled question");
        async move { run_prompt(&actor, prompt).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !matches!(
            events.recv().await.unwrap().kind(),
            AgentEventKind::RunStarted { .. }
        ) {}
    })
    .await
    .unwrap();
    actor.ask(Cancel).await.unwrap();
    assert_eq!(cancelled.await.unwrap().stop_reason, StopReason::Cancelled);
    drop(permit);
    wait_idle(&actor).await;

    let now = time::OffsetDateTime::now_utc();
    let task = f
        .store
        .create_task(Task {
            id: 0,
            public_id: uuid::Uuid::new_v4().to_string(),
            session_id: f.store.get_session(&f.id).await.unwrap().unwrap().id,
            kind: TaskKind::Recurring,
            status: TaskStatus::Active,
            expected_deliverable: None,
            acceptance_criteria: None,
            revision: 1,
            creation_key: None,
            completion_evidence: None,
            completed_at: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    let scheduled = actor
        .ask(ScheduledPrompt {
            schedule_public_id: "fixture-schedule".into(),
            turn_id: querymt_agent_core::model::TurnId::new(),
            task_public_id: task.public_id,
            prompt_text: "Scheduled work".into(),
            execution_limits: None,
            origin: crate::session::domain_schedule::ScheduleOrigin::Local,
        })
        .await
        .unwrap();
    assert_eq!(scheduled.stop_reason, StopReason::EndTurn);
    wait_idle(&actor).await;

    #[cfg(feature = "remote")]
    {
        use crate::agent::remote::test_helpers::fixtures::get_test_mesh;
        use crate::agent::session_actor::{PeerTurn, TurnAuthority};
        use querymt_remote::{
            NodeId,
            peer_access::{PeerGrant, PeerGrantKey},
        };
        let mesh = get_test_mesh().await;
        f.config.provider.set_mesh(Some(mesh.clone()));
        let store = mesh.quota_store();
        let key = PeerGrantKey {
            host: NodeId::from_peer_id(*mesh.peer_id()),
            peer: NodeId::from_peer_id(libp2p::PeerId::random()),
        };
        store
            .replace_grant(&key, uuid::Uuid::nil(), PeerGrant::Full)
            .await
            .unwrap();
        let mut prompt = text_prompt(&f.id, "Peer-granted question");
        prompt.authority =
            TurnAuthority::Peer(PeerTurn::test_peer(key, PeerGrant::Full, store.clone()));
        assert_eq!(
            run_prompt(&actor, prompt).await.stop_reason,
            StopReason::EndTurn
        );
        wait_idle(&actor).await;
    }

    let source = f.prompt("Parent thread").await;
    let child_id = f
        .store
        .fork_session(
            &f.id,
            &source,
            querymt_agent_core::session::domain::ForkOrigin::Delegation,
        )
        .await
        .unwrap();
    // Clear the inherited fork name so only the delegation-child gate can skip this turn.
    f.store
        .set_manual_session_title(&child_id, None)
        .await
        .unwrap();
    let (child, _) = f.actor(&child_id);
    assert_eq!(
        run_prompt(&child, text_prompt(&child_id, "Delegated work"))
            .await
            .stop_reason,
        StopReason::EndTurn
    );
    wait_idle(&child).await;
    assert!(!SESSIONS.lock().unwrap().contains(&child_id));
    assert!(!SESSIONS.lock().unwrap().contains(&f.id));
    assert!(f.calls.lock().unwrap().is_empty());
    assert!(
        f.store
            .claim_automatic_session_title(&child_id)
            .await
            .unwrap()
            .is_some()
    );

    // Migration 0043 sets this bit on every pre-upgrade row, checked in the SQLite upgrade suite.
    // Reproduce that row state in this runtime fixture before loading/prompting it.
    assert!(
        f.store
            .claim_automatic_session_title(&f.id)
            .await
            .unwrap()
            .is_some()
    );
    actor.stop_gracefully().await.unwrap();
    actor.wait_for_shutdown().await;
    let (legacy, _) = f.actor(&f.id);
    let _ = f.title(&f.id).await;
    assert_eq!(
        run_prompt(&legacy, text_prompt(&f.id, "Prompt after upgrade"))
            .await
            .stop_reason,
        StopReason::EndTurn
    );
    wait_idle(&legacy).await;
    wait_for_title_job(&f.id).await;
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn automatic_failure_does_not_retry_on_later_turns() {
    let f = Fixture::new(Some(answer("Invalid\nTitle"))).await;
    let (actor, _) = f.actor(&f.id);
    run_prompt(&actor, text_prompt(&f.id, "Fallback question")).await;
    tokio::time::timeout(Duration::from_secs(5), f.started.notified())
        .await
        .unwrap();
    wait_for_title_job(&f.id).await;
    assert_eq!(f.calls.lock().unwrap().len(), 1);
    assert_eq!(f.title(&f.id).await.as_deref(), Some("Fallback question"));
    run_prompt(&actor, text_prompt(&f.id, "Later question")).await;
    wait_idle(&actor).await;
    wait_for_title_job(&f.id).await;
    assert_eq!(f.calls.lock().unwrap().len(), 1);

    actor.stop_gracefully().await.unwrap();
    actor.wait_for_shutdown().await;
    let Fixture { dir, id, .. } = f;
    let restarted = Fixture::open(
        dir,
        Some(id),
        Some(answer("Valid recovered title")),
        true,
        None,
    )
    .await;
    let (actor, _) = restarted.actor(&restarted.id);
    run_prompt(
        &actor,
        text_prompt(&restarted.id, "Question after reopening"),
    )
    .await;
    wait_idle(&actor).await;
    wait_for_title_job(&restarted.id).await;
    assert_eq!(
        restarted.title(&restarted.id).await.as_deref(),
        Some("Fallback question")
    );
    assert!(restarted.calls.lock().unwrap().is_empty());
    assert_eq!(restarted.generate().await.unwrap(), "Valid recovered title");

    // No free title slot when the first eligible turn finishes is also a failed
    // attempt: it spends the claim, and a later turn does not generate instead.
    let busy = restarted
        .config
        .provider
        .create_session(None, None, &SessionExecutionConfig::default())
        .await
        .unwrap()
        .session()
        .public_id
        .clone();
    let (actor, _) = restarted.actor(&busy);
    assert!(SESSIONS.lock().unwrap().insert(busy.clone()));
    run_prompt(&actor, text_prompt(&busy, "Question while busy")).await;
    wait_idle(&actor).await;
    SESSIONS.lock().unwrap().remove(&busy);
    tokio::time::sleep(Duration::from_millis(50)).await;
    run_prompt(
        &actor,
        text_prompt(&busy, "Question after the pool frees up"),
    )
    .await;
    wait_idle(&actor).await;
    wait_for_title_job(&busy).await;
    assert_eq!(restarted.calls.lock().unwrap().len(), 1);
    assert_eq!(
        restarted.title(&busy).await.as_deref(),
        Some("Question while busy")
    );
}

async fn prompt_with_high_chat_effort(f: &Fixture) -> ActorRef<SessionActor> {
    let (actor, _) = f.actor(&f.id);
    actor
        .ask(SetReasoningEffort {
            effort: Some(ReasoningEffort::High),
        })
        .await
        .unwrap();
    assert_eq!(
        run_prompt(&actor, text_prompt(&f.id, "Question about effort"))
            .await
            .stop_reason,
        StopReason::EndTurn
    );
    wait_idle(&actor).await;
    wait_for_title_job(&f.id).await;
    actor
}

#[tokio::test]
async fn both_generation_paths_use_the_configured_title_effort() {
    let mut f = Fixture::new(Some(answer("Title using low effort"))).await;
    f.config.session_title.as_mut().unwrap().reasoning_effort = Some(ReasoningEffort::Low);
    f.effort.lock().unwrap().supported = true;
    let actor = prompt_with_high_chat_effort(&f).await;
    assert_eq!(
        f.title(&f.id).await.as_deref(),
        Some("Title using low effort")
    );
    assert_eq!(f.generate().await.unwrap(), "Title using low effort");
    assert_eq!(
        actor.ask(GetReasoningEffort).await.unwrap(),
        Some(ReasoningEffort::High)
    );
    let effort = f.effort.lock().unwrap();
    assert_eq!(
        effort.title,
        [(Some(ReasoningEffort::Low), Some(ReasoningEffort::Low)); 2]
    );
    assert_eq!(effort.chat, [Some(ReasoningEffort::High)]);
}

#[tokio::test]
async fn omitted_title_effort_leaves_the_provider_default_in_effect() {
    let f = Fixture::new(Some(answer("Use provider default"))).await;
    {
        let mut effort = f.effort.lock().unwrap();
        effort.supported = true;
        effort.title_default = Some(ReasoningEffort::Medium);
    }
    prompt_with_high_chat_effort(&f).await;
    assert_eq!(
        f.title(&f.id).await.as_deref(),
        Some("Use provider default")
    );
    let effort = f.effort.lock().unwrap();
    assert_eq!(effort.title, [(None, Some(ReasoningEffort::Medium))]);
    assert_eq!(effort.chat, [Some(ReasoningEffort::High)]);
}

#[tokio::test]
async fn unsupported_title_effort_preserves_the_existing_title() {
    let mut f = Fixture::new(Some(answer("Must not be committed"))).await;
    f.config.session_title.as_mut().unwrap().reasoning_effort = Some(ReasoningEffort::Max);
    prompt_with_high_chat_effort(&f).await;
    assert_eq!(
        f.title(&f.id).await.as_deref(),
        Some("Question about effort")
    );
    assert!(f.effort.lock().unwrap().title.is_empty());

    f.store
        .set_manual_session_title(&f.id, Some("Keep this name".into()))
        .await
        .unwrap();
    let mut events = f.config.subscribe_events();
    let unsupported = f.generate().await.unwrap_err();
    assert!(unsupported.to_string().contains("reasoning_effort"));
    assert!(f.effort.lock().unwrap().title.is_empty());
    {
        let mut effort = f.effort.lock().unwrap();
        effort.supported = true;
        effort.reject = true;
    }
    let rejected = f.generate().await.unwrap_err();
    assert!(rejected.to_string().contains("reasoning_effort"));
    assert_eq!(
        f.effort.lock().unwrap().title,
        [(Some(ReasoningEffort::Max), Some(ReasoningEffort::Max))]
    );
    assert_eq!(f.title(&f.id).await.as_deref(), Some("Keep this name"));
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(
            event.kind(),
            AgentEventKind::SessionMetadataUpdated { title: Some(_), .. }
        ));
    }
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
    f.config.session_title.as_mut().unwrap().provider = "title-provider".into();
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

async fn title_action(
    handle: &LocalAgentHandle,
    method: &str,
    params: Value,
) -> Result<Value, agent_client_protocol::Error> {
    call_ext_method(
        handle,
        ExtRequest::new(
            method,
            Arc::from(serde_json::value::to_raw_value(&params).unwrap()),
        ),
    )
    .await
}

#[tokio::test]
async fn explicit_regeneration_replaces_the_title_only_on_success() {
    for (reply, expected) in [
        ("Invalid\nresult", None),
        ("Valid replacement", Some("Valid replacement")),
    ] {
        let f = Fixture::new(Some(answer(reply))).await;
        let handle = LocalAgentHandle::from_config(Arc::new(f.config.clone()));
        f.prompt("Conversation to name").await;
        let original = f
            .store
            .set_manual_session_title(&f.id, Some("Manual override".into()))
            .await
            .unwrap()
            .state;
        let mut events = handle.subscribe_events();
        let response = title_action(
            &handle,
            "_querymt/session/regenerateTitle",
            json!({"sessionId": f.id}),
        )
        .await;
        let persisted = f
            .store
            .get_session_title_state(&f.id)
            .await
            .unwrap()
            .unwrap();
        let session = f.store.get_session(&f.id).await.unwrap().unwrap();
        if let Some(title) = expected {
            assert_eq!(persisted.title.as_deref(), Some(title));
            assert_eq!(session.name, None);
            assert_eq!(
                response.unwrap(),
                json!({"title": title, "updatedAt": persisted.updated_at})
            );
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let AgentEventKind::SessionMetadataUpdated { title: patch, .. } =
                        events.recv().await.unwrap().kind()
                    {
                        assert_eq!(
                            patch.as_ref().and_then(|title| title.as_deref()),
                            Some(title)
                        );
                        break;
                    }
                }
            })
            .await
            .unwrap();
        } else {
            assert_eq!(
                response.unwrap_err().data.unwrap()["code"],
                "title_invalid_result"
            );
            assert_eq!(persisted, original);
            assert_eq!(session.name.as_deref(), Some("Manual override"));
        }
        assert!(handle.registry.lock().await.get(&f.id).is_none());
    }
}

#[tokio::test]
async fn manual_edit_wins_against_an_in_flight_generation() {
    for (manual, expected) in [
        (json!("New manual title"), "New manual title"),
        (Value::Null, "Previous generated title"),
    ] {
        let gate = Arc::new(Barrier::new(2));
        let f = Fixture::open(
            tempfile::tempdir().unwrap(),
            None,
            Some(answer("Too late")),
            true,
            Some(gate.clone()),
        )
        .await;
        let handle = Arc::new(LocalAgentHandle::from_config(Arc::new(f.config.clone())));
        f.prompt("Conversation to name").await;
        let initial = f
            .store
            .get_session_title_state(&f.id)
            .await
            .unwrap()
            .unwrap();
        f.store
            .commit_generated_session_title(
                &f.id,
                initial.revision,
                "Previous generated title".into(),
                GeneratedTitleMode::Replace,
            )
            .await
            .unwrap()
            .unwrap();
        f.store
            .set_manual_session_title(&f.id, Some("Old override".into()))
            .await
            .unwrap();
        let mut events = handle.subscribe_events();
        let id = f.id.clone();
        let regenerate = tokio::spawn({
            let handle = handle.clone();
            async move {
                title_action(
                    &handle,
                    "_querymt/session/regenerateTitle",
                    json!({"sessionId": id}),
                )
                .await
            }
        });
        tokio::time::timeout(Duration::from_secs(5), f.started.notified())
            .await
            .unwrap();
        let saved = title_action(
            &handle,
            "_querymt/session/setTitle",
            json!({"sessionId": f.id, "title": manual}),
        )
        .await
        .unwrap();
        assert_eq!(saved["title"], expected);
        gate.wait().await;
        let err = regenerate.await.unwrap().unwrap_err();
        assert_eq!(err.data.unwrap()["code"], "title_conflict");
        assert_eq!(f.title(&f.id).await.as_deref(), Some(expected));

        // Fence the session stream so a mispublished stale patch cannot race the assertion.
        f.config
            .emit_event_persisted(
                &f.id,
                AgentEventKind::SessionMetadataUpdated {
                    title: None,
                    updated_at: None,
                },
            )
            .await
            .unwrap();
        let mut titles = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let AgentEventKind::SessionMetadataUpdated {
                title: Some(title), ..
            } = event.kind()
            {
                titles.push(title.clone());
            }
        }
        assert_eq!(titles, [Some(expected.to_owned())]);
    }
}

#[tokio::test]
async fn manual_only_title_service_regenerates_with_the_configured_pair() {
    let mut f = Fixture::new(Some(answer("Title from configured model"))).await;
    f.config.session_title.as_mut().unwrap().automatic = false;
    let (actor, _) = f.actor(&f.id);
    assert_eq!(
        run_prompt(&actor, text_prompt(&f.id, "Eligible conversation"))
            .await
            .stop_reason,
        StopReason::EndTurn
    );
    wait_idle(&actor).await;
    assert_eq!(
        f.title(&f.id).await.as_deref(),
        Some("Eligible conversation")
    );
    assert!(f.calls.lock().unwrap().is_empty());
    let before = f
        .store
        .get_session_llm_config(&f.id)
        .await
        .unwrap()
        .unwrap();
    let handle = LocalAgentHandle::from_config(Arc::new(f.config.clone()));
    let response = title_action(
        &handle,
        "_querymt/session/regenerateTitle",
        json!({"sessionId": f.id}),
    )
    .await
    .unwrap();
    assert_eq!(response["title"], "Title from configured model");
    assert_eq!(f.effort.lock().unwrap().title.len(), 1);
    let after = f
        .store
        .get_session_llm_config(&f.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (after.provider.as_str(), after.model.as_str()),
        ("mock", "chat-model")
    );
    assert_eq!(after.id, before.id);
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
