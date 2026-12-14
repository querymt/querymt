//! The two mode-reminder tests of the kernel's `agent/history_consistency_tests.rs`, moved
//! with `AgentModeMiddleware` (task 8.8; DEV-150 point 1; names and assertions are
//! unchanged). They run the real loop over a copy of the kernel test's `Run`/`Setup`/
//! `ScriptedProvider` rig, only the parts these two tests use; merging the copy with the
//! kernel's rig is task 9.5.

use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use querymt::chat::{ChatCall, ChatCapabilities, ChatMessage, ChatOutput, FinishReason, Tool};
use querymt::error::LLMError;
use querymt::plugin::{Fut, LLMProviderFactory};
use querymt::{LLMProvider, Usage};
use querymt_agent_core::history::filter_to_effective_history;
use querymt_agent_core::model::{AgentMessage, MessagePart, NoticeSource};
use querymt_agent_core::projection::{RequestTarget, project_request};
use querymt_agent_core::session::backend::StorageBackend;
use querymt_agent_runtime::agent::core::McpToolState;
use querymt_agent_runtime::extension::AgentRuntimeBuilder;
use querymt_agent_runtime::extension::hook_stages::PreCompactionRequest;
use querymt_agent_runtime::extension::hook_stages::PreCompactionResult;
use querymt_agent_runtime::extension::scripted_stage_tests::{
    Scripted, Stages, state_owner_rules_and_workspace_changes,
};
use querymt_agent_runtime::middleware::Middleware;
use querymt_agent_runtime::session::provider::SessionProvider;
use querymt_agent_runtime::test_utils::{
    CompactionTrigger, UndoTestFixture, mock_querymt_tool_call,
};
use querymt_agent_runtime::tools::{Tool as _, builtins::WriteFileTool};

use crate::AgentModeMiddleware;

/// What the scripted provider answers request number `index` with.
type Script = dyn Fn(usize) -> ChatOutput + Send + Sync;

/// One request as the provider received it.
#[derive(Clone)]
struct Seen {
    messages: Vec<ChatMessage>,
}

struct Inner {
    script: Box<Script>,
    tools: Vec<Tool>,
    /// What the provider declares (the model profile of the provider it
    /// stands for).
    capabilities: ChatCapabilities,
    seen: Mutex<Vec<Seen>>,
    /// Differences found between a request and a reload, one line each.
    divergences: Mutex<Vec<String>>,
    /// The store to reload from and the session to reload.
    reload: OnceLock<(Arc<SessionProvider>, String)>,
}

/// A provider that answers from a script and checks every request against a
/// reload of the session.
#[derive(Clone)]
struct ScriptedProvider(Arc<Inner>);

impl ScriptedProvider {
    fn new(
        tool_updates: bool,
        script: impl Fn(usize) -> ChatOutput + Send + Sync + 'static,
    ) -> Self {
        Self::with_capabilities(
            ChatCapabilities::NONE.with_tool_updates(tool_updates),
            script,
        )
    }

    fn with_capabilities(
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
        }))
    }

    fn seen(&self) -> Vec<Seen> {
        self.0.seen.lock().unwrap().clone()
    }

    fn divergences(&self) -> Vec<String> {
        self.0.divergences.lock().unwrap().clone()
    }

    /// Compare `call` with the request a fresh load of the session prepares.
    async fn compare_with_reload(&self, index: usize, call: &ChatCall<'_>) {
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
        let model = handle
            .resolve_model_for_tests()
            .await
            .expect("model resolves");
        let target = handle.output_target_for_tests(&model, &stored);
        let projected = project_request(
            &stored,
            &RequestTarget {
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
fn durable(messages: &[ChatMessage]) -> Vec<serde_json::Value> {
    messages
        .iter()
        .map(|message| {
            let mut message = message.clone();
            message.cache = None;
            serde_json::to_value(message).unwrap()
        })
        .collect()
}

fn first_difference(sent: &[serde_json::Value], reloaded: &[serde_json::Value]) -> Option<String> {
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

    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        let index = {
            let mut seen = self.0.seen.lock().unwrap();
            seen.push(Seen {
                messages: call.messages.to_vec(),
            });
            seen.len() - 1
        };
        self.compare_with_reload(index, call).await;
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

struct ScriptedFactory(ScriptedProvider);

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

fn usage(input_tokens: u32) -> Usage {
    Usage {
        input_tokens,
        output_tokens: 5,
        ..Usage::default()
    }
}

/// A reply that calls `write_file` once and reports `used` tokens of context.
fn write_call(index: usize, used: u32) -> ChatOutput {
    ChatOutput::from_projections(
        None,
        Some("writing".into()),
        Some(vec![mock_querymt_tool_call(
            &format!("write-{index}"),
            "write_file",
            &serde_json::json!({"path": format!("step-{index}.txt"), "content": "x"}).to_string(),
        )]),
        Some(usage(used)),
        Some(FinishReason::ToolCalls),
    )
}

fn done(used: u32) -> ChatOutput {
    done_saying("done", used)
}

fn done_saying(text: &str, used: u32) -> ChatOutput {
    ChatOutput::from_projections(
        None,
        Some(text.into()),
        None,
        Some(usage(used)),
        Some(FinishReason::Stop),
    )
}

// ---- the run ----

struct Run {
    fixture: UndoTestFixture,
    provider: ScriptedProvider,
    session: String,
}

#[derive(Default)]
struct Setup {
    stages: Option<Stages>,
    middleware: Vec<Arc<dyn Middleware>>,
}

impl Run {
    async fn new(provider: ScriptedProvider, setup: Setup) -> Self {
        let fixture = UndoTestFixture::with_factory_configured(
            Arc::new(ScriptedFactory(provider.clone())),
            setup.stages,
            setup.middleware,
            |builder| builder,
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
            .register_session_actor_with_mcp(&session, &cwd, McpToolState::empty())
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
        }
    }

    async fn prompt(&self, text: &str) {
        self.fixture
            .prompt_to_completion(&self.session, text)
            .await
            .expect("run completes");
    }

    async fn stored(&self) -> Vec<querymt_agent_core::model::AgentMessage> {
        self.fixture
            .storage
            .session_store()
            .get_history(&self.session)
            .await
            .expect("history")
    }

    /// The run made `requests` model requests and every one matched a reload.
    fn assert_matches_a_reload(&self, requests: usize) {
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

fn text_of(messages: &[ChatMessage]) -> String {
    serde_json::to_string(messages).unwrap()
}
/// The stages of a run that has handlers: what `register` adds, and the two
/// predicates the hooks extension registers when it is enabled.
fn stages_with(register: impl FnOnce(&mut AgentRuntimeBuilder) + Send + 'static) -> Stages {
    Stages::new(|b| {
        state_owner_rules_and_workspace_changes(b);
        register(b);
    })
}

/// A `pre_compaction` handler that supplies the summary.
fn register_summary(b: &mut AgentRuntimeBuilder, summary: &str) {
    let summary = summary.to_string();
    b.handler::<PreCompactionRequest>(Scripted::<PreCompactionRequest>::with(move || {
        PreCompactionResult {
            custom_summary: Some(summary.clone()),
            ..Default::default()
        }
    }));
}

fn custom_summary_hooks(summary: &str) -> Stages {
    let summary = summary.to_string();
    stages_with(move |b| register_summary(b, &summary))
}

/// The messages stored after the compaction summary, in an effective history.
fn after_the_summary(effective: &[AgentMessage]) -> &[AgentMessage] {
    let at = effective
        .iter()
        .position(|message| {
            message
                .parts
                .iter()
                .any(|part| matches!(part, MessagePart::Compaction { .. }))
        })
        .expect("the history holds a compaction summary");
    &effective[at + 1..]
}

fn notice_sources(message: &AgentMessage) -> Vec<NoticeSource> {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            MessagePart::Notice { source, .. } => Some(*source),
            _ => None,
        })
        .collect()
}

/// run-history-consistency / Continuation and mode reminder share one message.
#[tokio::test]
async fn continuation_and_mode_reminder_share_one_message() {
    use querymt_agent_runtime::agent::core::AgentMode;

    let provider = ScriptedProvider::new(false, |index| match index {
        0 => write_call(0, 900),
        _ => done(10),
    });
    let mut reminders = std::collections::HashMap::new();
    reminders.insert(AgentMode::Plan, "plan reminder".to_string());
    let run = Run::new(
        provider,
        compacting_run_setup(vec![Arc::new(AgentModeMiddleware::with_reminders(
            reminders,
        ))]),
    )
    .await;
    run.fixture
        .handle
        .local_session_ref(&run.session)
        .await
        .expect("session actor")
        .set_mode(AgentMode::Plan)
        .await
        .expect("set mode");

    run.prompt("run 0").await;

    let effective = filter_to_effective_history(run.stored().await);
    let notice_messages: Vec<_> = after_the_summary(&effective)
        .iter()
        .filter(|message| !notice_sources(message).is_empty())
        .collect();
    assert_eq!(
        notice_messages.len(),
        1,
        "one message after the summary holds the notices: {notice_messages:?}"
    );
    let mut sources = notice_sources(notice_messages[0]);
    sources.sort_by_key(|source| format!("{source:?}"));
    assert_eq!(sources, [NoticeSource::AgentMode, NoticeSource::Compaction]);
    run.assert_matches_a_reload(2);
}

/// The compaction in the middle of a run removes what the run had stored; the
/// next request stores it again.
fn compacting_run_setup(extra: Vec<Arc<dyn Middleware>>) -> Setup {
    let mut middleware: Vec<Arc<dyn Middleware>> = extra;
    middleware.push(Arc::new(CompactionTrigger::at_window(1000)));
    Setup {
        stages: Some(custom_summary_hooks("what happened so far")),
        middleware,
        ..Setup::default()
    }
}

fn count_parts(
    stored: &[querymt_agent_core::model::AgentMessage],
    matches: impl Fn(&MessagePart) -> bool,
) -> usize {
    stored
        .iter()
        .flat_map(|message| &message.parts)
        .filter(|part| matches(part))
        .count()
}

/// run-history-consistency / Mode reminder compacted away is stored again.
#[tokio::test]
async fn mode_reminder_compacted_away_is_stored_again() {
    use querymt_agent_runtime::agent::core::AgentMode;

    let provider = ScriptedProvider::new(false, |index| match index {
        0 => write_call(0, 900),
        _ => done(10),
    });
    let mut reminders = std::collections::HashMap::new();
    reminders.insert(AgentMode::Plan, "plan reminder".to_string());
    let run = Run::new(
        provider,
        compacting_run_setup(vec![Arc::new(AgentModeMiddleware::with_reminders(
            reminders,
        ))]),
    )
    .await;
    run.fixture
        .handle
        .local_session_ref(&run.session)
        .await
        .expect("session actor")
        .set_mode(AgentMode::Plan)
        .await
        .expect("set mode");

    run.prompt("run 0").await;

    let stored = run.stored().await;
    assert!(
        count_parts(&stored, |part| matches!(
            part,
            MessagePart::Compaction { .. }
        )) > 0
    );
    assert_eq!(
        count_parts(&stored, |part| matches!(
            part,
            MessagePart::Notice {
                source: NoticeSource::AgentMode,
                ..
            }
        )),
        2,
        "stored before the compaction and again after it"
    );
    assert!(text_of(&run.provider.seen()[1].messages).contains("plan reminder"));
    run.assert_matches_a_reload(2);
}
