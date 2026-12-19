//! The turn-loop harness of the execution tests: a state machine over a mocked store and a
//! mocked provider, run through `run_turn`. A gated fixture module (task 8.8, deviations.md
//! DEV-149 tests point 1.4 and 1.6, DEV-154): `pub` only under `test-support`, so the tests
//! that move with `ParallelEditGuard` can build it. The fields are `pub(crate)` (the kernel
//! tests read them); the package's tests use the accessors.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use querymt::LLMParams;
use querymt::chat::Tool;
use tempfile::TempDir;
use time::OffsetDateTime;
use tokio::sync::{Mutex, oneshot};

use crate::agent::agent_config::KernelContext;
use crate::agent::core::ToolPolicy;
use crate::agent::execution::CycleOutcome;
use crate::agent::execution::turn::{Turn, TurnEnv};
use crate::extension::scripted_stage_tests::Stages;
use crate::session::backend::StorageBackend;
use crate::session::domain::{Task, TaskKind, TaskStatus};
use crate::session::provider::SessionHandle;
use crate::session::runtime::RuntimeContext;
use crate::session::store::SessionStore;
use crate::test_utils::{
    MockLlmProvider, MockSessionStore, SharedLlmProvider, TestProviderFactory, mock_llm_config,
    mock_plugin_registry, mock_session,
};
use crate::tools::{Tool as AgentTool, ToolRegistry};

/// A turn over a mocked store and provider.
pub struct TestHarness {
    pub config: Arc<KernelContext>,
    pub env: TurnEnv,
    pub turn: Turn,
    /// The config `env`'s tool set and accounting were built from.
    pub(crate) env_config: Arc<KernelContext>,
    pub(crate) provider: Arc<Mutex<MockLlmProvider>>,
    pub stored_messages: Arc<StdMutex<Vec<querymt_agent_core::model::AgentMessage>>>,
    pub(crate) history_writes: Arc<AtomicUsize>,
    /// While set, the store rejects the write of an assistant message.
    pub(crate) fail_assistant_writes: Arc<AtomicBool>,
    pub(crate) _temp_dir: TempDir,
}

/// Queue one provider response carrying `calls`, then a final text response.
pub async fn expect_tool_batch_then_done(
    harness: &TestHarness,
    calls: Vec<querymt::ToolCall>,
    final_expected: bool,
) {
    let mut seq = mockall::Sequence::new();
    harness
        .provider_mut()
        .await
        .expect_chat_with_tools()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_, _| {
            Ok(crate::test_utils::MockChatResponse::with_tools("", calls.clone()).into())
        });
    if final_expected {
        harness
            .provider_mut()
            .await
            .expect_chat_with_tools()
            .times(1)
            .in_sequence(&mut seq)
            .returning(|_, _| Ok(crate::test_utils::MockChatResponse::text_only("done").into()));
    }
}

/// `(call_id, is_error)` of every stored tool result, in storage order.
pub fn stored_tool_results(harness: &TestHarness) -> Vec<(String, bool)> {
    harness
        .stored_messages
        .lock()
        .unwrap()
        .iter()
        .flat_map(|message| message.parts.iter())
        .filter_map(|part| match part {
            querymt_agent_core::model::MessagePart::ToolResult {
                call_id, is_error, ..
            } => Some((call_id.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

impl TestHarness {
    /// The config the next run uses.
    pub fn config(&self) -> &Arc<KernelContext> {
        &self.config
    }

    /// Replace the config the next run uses.
    pub fn set_config(&mut self, config: Arc<KernelContext>) {
        self.config = config;
    }

    /// A harness whose store holds `history`.
    pub async fn new(
        history: Vec<querymt_agent_core::model::AgentMessage>,
        delegation_sender: Option<oneshot::Sender<String>>,
    ) -> Self {
        Self::new_with_tools(history, delegation_sender, Vec::new()).await
    }

    pub(crate) async fn new_with_tools(
        history: Vec<querymt_agent_core::model::AgentMessage>,
        delegation_sender: Option<oneshot::Sender<String>>,
        tools: Vec<Tool>,
    ) -> Self {
        Self::assemble(history, delegation_sender, tools).await
    }

    async fn assemble(
        history: Vec<querymt_agent_core::model::AgentMessage>,
        delegation_sender: Option<oneshot::Sender<String>>,
        tools: Vec<Tool>,
    ) -> Self {
        let session_id = "sess-test".to_string();
        let provider = Arc::new(Mutex::new(MockLlmProvider::new()));
        let shared_provider = SharedLlmProvider {
            inner: provider.clone(),
            tools: tools.into_boxed_slice(),
        };
        let factory = Arc::new(TestProviderFactory::new(shared_provider));

        // Use shared helper to create mock plugin registry
        let (registry, temp_dir) = mock_plugin_registry(factory).expect("mock registry");
        let registry = Arc::new(registry);

        let mut store = MockSessionStore::new();
        let session = mock_session(&session_id);
        let session_for_context = session.clone();
        let session_for_expectation = session.clone();
        let llm_config = mock_llm_config();
        let history = Arc::new(history);
        let delegation_sender = Arc::new(StdMutex::new(delegation_sender));
        let stored_messages = Arc::new(StdMutex::new(Vec::new()));

        store
            .expect_get_session()
            .returning(move |_| Ok(Some(session_for_expectation.clone())))
            .times(0..);
        let history_for_effective = history.clone();
        store
            .expect_get_history()
            .returning(move |_| Ok((*history).clone()))
            .times(0..);
        store
            .expect_get_effective_history()
            .returning(move |_| Ok((*history_for_effective).clone()))
            .times(0..);
        store
            .expect_get_session_llm_config()
            .returning(move |_| Ok(Some(llm_config.clone())))
            .times(0..);
        let llm_config_for_handle = mock_llm_config();
        store
            .expect_get_llm_config()
            .returning(move |_| Ok(Some(llm_config_for_handle.clone())))
            .times(0..);
        store
            .expect_get_session_execution_config()
            .returning(|_| Ok(None))
            .times(0..);
        store
            .expect_get_session_control()
            .returning(|_| Ok(None))
            .times(0..);
        store
            .expect_get_session_provider_node_id()
            .returning(|_| Ok(None))
            .times(0..);
        let history_writes = Arc::new(AtomicUsize::new(0));
        let stored_messages_for_mock = stored_messages.clone();
        let history_writes_for_mock = history_writes.clone();
        let fail_assistant_writes = Arc::new(AtomicBool::new(false));
        let fail_for_mock = fail_assistant_writes.clone();
        store
            .expect_add_message()
            .returning(move |_, message| {
                if fail_for_mock.load(Ordering::SeqCst)
                    && message.role == querymt::chat::ChatRole::Assistant
                {
                    return Err(crate::session::error::SessionError::Other(
                        "disk full".into(),
                    ));
                }
                stored_messages_for_mock.lock().unwrap().push(message);
                history_writes_for_mock.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .times(0..);
        store
            .expect_append_progress_entry()
            .returning(|_| Ok(()))
            .times(0..);
        store
            .expect_get_current_intent_snapshot()
            .returning(|_| Ok(None))
            .times(0..);
        store
            .expect_create_and_set_current_intent_snapshot()
            .returning(|_, mut snapshot| {
                snapshot.id = 1;
                Ok(snapshot)
            })
            .times(0..);
        store
            .expect_list_delegations()
            .returning(|_| Ok(vec![]))
            .times(0..);
        store
            .expect_mark_tool_results_compacted()
            .returning(|_, _| Ok(0))
            .times(0..);
        store
            .expect_create_delegation()
            .returning(move |mut delegation| {
                if let Ok(mut sender) = delegation_sender.lock()
                    && let Some(tx) = sender.take()
                {
                    let _ = tx.send(delegation.public_id.clone());
                }
                // Assign a DB ID if not set
                if delegation.id == 0 {
                    delegation.id = 1;
                }
                Ok(delegation)
            })
            .times(0..);

        let store: Arc<dyn SessionStore> = Arc::new(store);
        let provider_context = crate::session::provider::SessionProvider::new(
            registry,
            store.clone(),
            LLMParams::new().provider("mock").model("mock-model"),
        );
        let provider_context = Arc::new(provider_context);

        let context = SessionHandle::new(provider_context.clone(), session_for_context)
            .await
            .expect("context");

        let mut runtime_context = RuntimeContext::new(store.clone(), session_id.clone())
            .await
            .expect("runtime context");
        runtime_context
            .load_working_context()
            .await
            .expect("load context");

        let event_journal_storage = Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .expect("create event journal storage"),
        );

        let builder = crate::agent::agent_config_builder::AgentConfigBuilder::from_provider(
            event_journal_storage.clone(),
            provider_context,
            event_journal_storage.event_journal(),
        )
        .with_tool_policy(ToolPolicy::ProviderOnly);
        let config = Arc::new(builder.build());

        // Create a SessionRuntime for the execution context
        let session_runtime = crate::agent::core::SessionRuntime::new(
            None,
            HashMap::new(),
            crate::agent::core::McpToolState::empty(),
        );

        let (mut env, turn) =
            crate::test_utils::turn_parts(&config, context, session_runtime, runtime_context).await;
        env.tool_config.policy = ToolPolicy::ProviderOnly;

        Self {
            env_config: config.clone(),
            config,
            env,
            turn,
            provider,
            stored_messages,
            history_writes,
            fail_assistant_writes,
            _temp_dir: temp_dir,
        }
    }

    /// Rebuild what `env` derives from the config (tool set, accounting) when
    /// a test replaced the config after the harness was built.
    pub(crate) async fn refresh_env(&mut self) {
        if Arc::ptr_eq(&self.env_config, &self.config) {
            return;
        }
        self.env.tool_set = TurnEnv::build_tool_set(
            &self.config,
            &self.env.runtime,
            &self.env.session_id,
            &self.env.tool_config,
        );
        self.env.cycle_accounting = querymt_agent_services::accounting::CycleAccounting::begin(
            self.config
                .event_sink
                .session_accounting(&self.env.session_id)
                .await
                .expect("session accounting"),
        );
        self.env_config = self.config.clone();
    }

    /// Run the turn to its outcome.
    pub async fn run(&mut self) -> CycleOutcome {
        self.run_result().await.expect("state machine")
    }

    pub(crate) async fn run_result(
        &mut self,
    ) -> Result<CycleOutcome, crate::agent::execution::TurnError> {
        self.refresh_env().await;
        self.turn.history = crate::agent::execution::turn::History::load(&self.env.session_handle)
            .await
            .expect("history loads");
        crate::agent::execution::run_turn(
            &self.config,
            &self.env,
            &mut self.turn,
            crate::agent::core::AgentMode::Build,
        )
        .await
    }

    /// The mocked provider, to set its expectations.
    pub async fn provider_mut(&self) -> tokio::sync::MutexGuard<'_, MockLlmProvider> {
        self.provider.lock().await
    }

    /// Replace the config with one that has `tools` as its built-in tools.
    pub fn with_builtin_tools(&mut self, tools: Vec<Arc<dyn AgentTool>>) {
        self.with_builtin_tools_and_hooks(tools, Stages::none());
    }

    /// As `with_builtin_tools`, with the hook handlers of `stages`.
    pub fn with_builtin_tools_and_hooks(&mut self, tools: Vec<Arc<dyn AgentTool>>, stages: Stages) {
        let mut registry = ToolRegistry::new();
        registry.extend(tools);
        let mut config = crate::agent::agent_config_builder::AgentConfigBuilder::from_provider(
            self.config.storage.clone(),
            self.config.provider.clone(),
            self.config.event_sink.journal().clone(),
        )
        .with_tool_policy(ToolPolicy::BuiltInOnly)
        .with_tool_registry(registry)
        .build();
        stages.apply(&mut config);
        self.config = Arc::new(config);
        self.env.tool_config.policy = ToolPolicy::BuiltInOnly;
    }

    pub(crate) fn enable_task_completion_guard(&mut self, enabled: bool) {
        let mut policy = self.config.execution_policy.clone();
        policy.task_completion_guard = enabled;
        self.config = Arc::new(
            crate::agent::agent_config_builder::AgentConfigBuilder::from_provider(
                self.config.storage.clone(),
                self.config.provider.clone(),
                self.config.event_sink.journal().clone(),
            )
            .with_tool_policy(ToolPolicy::ProviderOnly)
            .with_execution_policy(policy)
            .build(),
        );
    }

    /// Rebuild the config with one extra middleware and a stop-recovery limit.
    pub(crate) fn install_stop_recovery(
        &mut self,
        middleware: impl crate::middleware::Middleware + 'static,
        max_stop_recoveries: u8,
    ) {
        let mut policy = self.config.execution_policy.clone();
        policy.max_stop_recoveries = max_stop_recoveries;
        self.config = Arc::new(
            crate::agent::agent_config_builder::AgentConfigBuilder::from_provider(
                self.config.storage.clone(),
                self.config.provider.clone(),
                self.config.event_sink.journal().clone(),
            )
            .with_tool_policy(ToolPolicy::ProviderOnly)
            .with_execution_policy(policy)
            .with_middleware(middleware)
            .build(),
        );
    }

    pub(crate) fn set_task(&mut self, status: TaskStatus, kind: TaskKind) {
        let now = OffsetDateTime::now_utc();
        self.turn.state.active_task = Some(Task {
            id: 1,
            public_id: "task-1".to_string(),
            session_id: 1,
            kind,
            status,
            expected_deliverable: Some("finish work".to_string()),
            acceptance_criteria: None,
            revision: 1,
            creation_key: None,
            completion_evidence: None,
            completed_at: None,
            created_at: now,
            updated_at: now,
        });
    }
}
