//! The turn loop with a running delegation: a steer suspends the wait and the
//! run waits again. Moved from `agent/execution_tests.rs` with a copy of its
//! `TestHarness` (the harness registers the `delegate` tool here, task 8.3).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use mockall::Sequence;
use querymt::LLMParams;
use querymt::chat::Tool;
use tempfile::TempDir;
use tokio::sync::{Mutex, oneshot};

use querymt_agent_core::events::AgentEventKind;
use querymt_agent_kernel::acp::protocol::ContentBlock;
use querymt_agent_kernel::agent::agent_config::KernelContext;
use querymt_agent_kernel::agent::core::ToolPolicy;
use querymt_agent_kernel::agent::execution::CycleOutcome;
use querymt_agent_kernel::agent::execution::turn::{Turn, TurnEnv};
use querymt_agent_kernel::session::backend::StorageBackend;
use querymt_agent_kernel::session::provider::SessionHandle;
use querymt_agent_kernel::session::runtime::RuntimeContext;
use querymt_agent_kernel::session::store::SessionStore;
use querymt_agent_kernel::test_utils::{
    MockChatResponse, MockLlmProvider, MockSessionStore, SharedLlmProvider, TestProviderFactory,
    mock_llm_config, mock_plugin_registry, mock_querymt_tool_call, mock_session,
};

// Mock implementations moved to querymt_agent_kernel::test_utils::mocks

struct TestHarness {
    config: Arc<KernelContext>,
    session_id: String,
    env: TurnEnv,
    turn: Turn,
    /// The config `env`'s tool set and accounting were built from.
    env_config: Arc<KernelContext>,
    provider: Arc<Mutex<MockLlmProvider>>,
    _temp_dir: TempDir,
}

impl TestHarness {
    async fn new(
        history: Vec<querymt_agent_core::model::AgentMessage>,
        delegation_sender: Option<oneshot::Sender<String>>,
    ) -> Self {
        Self::new_with_tools(history, delegation_sender, Vec::new()).await
    }

    async fn new_with_tools(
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
                    return Err(querymt_agent_kernel::session::error::SessionError::Other(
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
        let provider_context = querymt_agent_kernel::session::provider::SessionProvider::new(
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
            querymt_agent_kernel::session::sqlite_storage::SqliteStorage::connect(
                ":memory:".into(),
            )
            .await
            .expect("create event journal storage"),
        );

        let mut builder =
            querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder::from_provider(
                event_journal_storage.clone(),
                provider_context,
                event_journal_storage.event_journal(),
            )
            .with_tool_policy(ToolPolicy::ProviderOnly);
        // The turn asks the `delegate` tool what a finished call sets off, so
        // the harness registers it (its calls still run on the mock provider).
        let (roster, _roster_dir) = crate::roster::test_roster().await;
        let waiter = Arc::new(crate::wait::DelegationWaiter::new(
            event_journal_storage.event_journal(),
            builder.event_fanout(),
            Default::default(),
        ));
        builder
            .tool_registry_mut()
            .add(Arc::new(crate::delegate::DelegateTool::new(roster, waiter)));
        let config = Arc::new(builder.build());

        // Create a SessionRuntime for the execution context
        let session_runtime = querymt_agent_kernel::agent::core::SessionRuntime::new(
            None,
            HashMap::new(),
            querymt_agent_kernel::agent::core::McpToolState::empty(),
        );

        let (mut env, turn) = querymt_agent_kernel::test_utils::turn_parts(
            &config,
            context,
            session_runtime,
            runtime_context,
        )
        .await;
        env.tool_config.policy = ToolPolicy::ProviderOnly;

        Self {
            env_config: config.clone(),
            config,
            session_id,
            env,
            turn,
            provider,
            _temp_dir: temp_dir,
        }
    }

    /// Rebuild what `env` derives from the config (tool set, accounting) when
    /// a test replaced the config after the harness was built.
    async fn refresh_env(&mut self) {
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

    async fn run(&mut self) -> CycleOutcome {
        self.run_result().await.expect("state machine")
    }

    async fn run_result(
        &mut self,
    ) -> Result<CycleOutcome, querymt_agent_kernel::agent::execution::TurnError> {
        self.refresh_env().await;
        self.turn.history =
            querymt_agent_kernel::agent::execution::turn::History::load(&self.env.session_handle)
                .await
                .expect("history loads");
        querymt_agent_kernel::agent::execution::run_turn(
            &self.config,
            &self.env,
            &mut self.turn,
            querymt_agent_kernel::agent::core::AgentMode::Build,
        )
        .await
    }

    async fn provider_mut(&self) -> tokio::sync::MutexGuard<'_, MockLlmProvider> {
        self.provider.lock().await
    }
}

#[tokio::test]
async fn test_waiting_for_event_delegation() {
    let (delegation_tx, delegation_rx) = oneshot::channel();
    let mut harness = TestHarness::new(vec![], Some(delegation_tx)).await;
    let tool_call = mock_querymt_tool_call(
        "call-1",
        "delegate",
        r#"{"target_agent_id":"agent","objective":"task"}"#,
    );
    let mut seq = Sequence::new();

    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_| Ok(MockChatResponse::with_tools("", vec![tool_call.clone()]).into()));
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(MockChatResponse::text_only("done").into()));
    harness
        .provider_mut()
        .await
        .expect_call_tool()
        .returning(|_, _| {
            Ok(vec![querymt::chat::ToolResultPart::Text {
                text: "ok".to_string(),
            }])
        })
        .times(1);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let session_id = harness.session_id.clone();
    let config = harness.config.clone();
    tokio::spawn(async move {
        let delegation_id = delegation_rx.await.expect("delegation id");
        config.emit_event(
            &session_id,
            AgentEventKind::DelegationCompleted {
                delegation_id,
                result: Some("done".to_string()),
            },
        );
    });

    let outcome = harness.run().await;

    assert_eq!(outcome, CycleOutcome::Completed);
}

/// A steer suspends the delegation wait. When the model then answers with
/// text, the run does not end with the delegation still owed: it waits again
/// and the model receives the result.
#[tokio::test]
async fn a_run_ending_after_a_steer_waits_for_its_suspended_delegation() {
    let (delegation_tx, delegation_rx) = oneshot::channel();
    let mut harness = TestHarness::new(vec![], Some(delegation_tx)).await;
    let inbox = Arc::new(
        querymt_agent_kernel::agent::turn_control::SteeringInbox::new(
            querymt_agent_core::model::TurnId::new(),
        ),
    );
    harness.env.steering = Some(inbox.clone());
    let tool_call = mock_querymt_tool_call(
        "call-1",
        "delegate",
        r#"{"target_agent_id":"agent","objective":"task"}"#,
    );
    let (answered_tx, mut answered_rx) = tokio::sync::mpsc::unbounded_channel();
    let seen = Arc::new(StdMutex::new(Vec::<String>::new()));
    let mut seq = Sequence::new();
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_| Ok(MockChatResponse::with_tools("", vec![tool_call.clone()]).into()));
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_| {
            let _ = answered_tx.send(());
            Ok(MockChatResponse::text_only("still running").into())
        });
    let recorded = seen.clone();
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |messages| {
            recorded.lock().unwrap().push(
                messages
                    .iter()
                    .map(|message| message.text())
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            Ok(MockChatResponse::text_only("done").into())
        });
    harness
        .provider_mut()
        .await
        .expect_call_tool()
        .returning(|_, _| {
            Ok(vec![querymt::chat::ToolResultPart::Text {
                text: "ok".to_string(),
            }])
        })
        .times(1);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let session_id = harness.session_id.clone();
    let config = harness.config.clone();
    tokio::spawn(async move {
        let delegation_id = delegation_rx.await.expect("delegation id");
        inbox
            .push(
                "steer-1".to_string(),
                None,
                vec![ContentBlock::Text(
                    querymt_agent_kernel::acp::protocol::TextContent::new("how is it going?"),
                )],
            )
            .await
            .expect("steering is queued");
        // The model has answered the steer; only now does the delegate end.
        answered_rx.recv().await.expect("the steer is answered");
        config.emit_event(
            &session_id,
            AgentEventKind::DelegationCompleted {
                delegation_id,
                result: Some("delegate-result".to_string()),
            },
        );
    });

    let outcome = tokio::time::timeout(Duration::from_secs(10), harness.run())
        .await
        .expect("the run ends once the delegation reported");

    assert_eq!(outcome, CycleOutcome::Completed);
    let seen = seen.lock().unwrap();
    assert!(
        seen[0].contains("delegate-result"),
        "the result reaches the model: {}",
        seen[0]
    );
}

/// Issue #1300: the run's end waits for a delegation a steer suspended. The
/// run is still going, so a second steer sent during that wait is accepted
/// (it was refused with `RunClosing`: the end of the run had closed the
/// inbox before deciding to wait), ends the wait and reaches the model; the
/// run then waits again and still gets the delegate's result.
#[tokio::test]
async fn a_steer_during_the_run_end_wait_is_accepted_and_applied() {
    let (delegation_tx, delegation_rx) = oneshot::channel();
    let mut harness = TestHarness::new(vec![], Some(delegation_tx)).await;
    let inbox = Arc::new(
        querymt_agent_kernel::agent::turn_control::SteeringInbox::new(
            querymt_agent_core::model::TurnId::new(),
        ),
    );
    harness.env.steering = Some(inbox.clone());
    // The run's phases, as the session actor would see them: the second
    // steer is sent once the run is waiting again after the first answer.
    let (phase_tx, mut phases) = tokio::sync::watch::channel(
        querymt_agent_kernel::agent::turn_control::RunSignal::starting(),
    );
    harness.env.phase_reporter = Some(phase_tx);
    let tool_call = mock_querymt_tool_call(
        "call-1",
        "delegate",
        r#"{"target_agent_id":"agent","objective":"task"}"#,
    );
    let (answered_tx, mut answered_rx) = tokio::sync::mpsc::unbounded_channel();
    let seen = Arc::new(StdMutex::new(Vec::<String>::new()));
    let text_of = |messages: &[querymt::chat::ChatMessage]| {
        messages
            .iter()
            .map(|message| message.text())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut seq = Sequence::new();
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |_| Ok(MockChatResponse::with_tools("", vec![tool_call.clone()]).into()));
    // The answers to the first and the second steer: each ends the run, which
    // then waits for the delegation.
    for answer in ["still running", "noted"] {
        let answered = answered_tx.clone();
        let recorded = seen.clone();
        harness
            .provider_mut()
            .await
            .expect_chat()
            .times(1)
            .in_sequence(&mut seq)
            .returning(move |messages| {
                recorded.lock().unwrap().push(text_of(messages));
                let _ = answered.send(());
                Ok(MockChatResponse::text_only(answer).into())
            });
    }
    let recorded = seen.clone();
    harness
        .provider_mut()
        .await
        .expect_chat()
        .times(1)
        .in_sequence(&mut seq)
        .returning(move |messages| {
            recorded.lock().unwrap().push(text_of(messages));
            Ok(MockChatResponse::text_only("done").into())
        });
    harness
        .provider_mut()
        .await
        .expect_call_tool()
        .returning(|_, _| {
            Ok(vec![querymt::chat::ToolResultPart::Text {
                text: "ok".to_string(),
            }])
        })
        .times(1);
    harness
        .provider_mut()
        .await
        .expect_tools()
        .return_const(None)
        .times(0..);

    let session_id = harness.session_id.clone();
    let config = harness.config.clone();
    let steer = |text: &'static str| {
        vec![ContentBlock::Text(
            querymt_agent_kernel::acp::protocol::TextContent::new(text),
        )]
    };
    let steering = async move {
        let delegation_id = delegation_rx.await.expect("delegation id");
        inbox
            .push("steer-1".to_string(), None, steer("how is it going?"))
            .await
            .expect("the first steer is accepted");
        // The model is answering the first steer (the run reported `Model`
        // for that request). The next `Waiting` is the run-end wait for the
        // suspended delegation, not the first delegation wait.
        answered_rx
            .recv()
            .await
            .expect("the first steer is answered");
        phases
            .wait_for(|signal| {
                signal.phase == querymt_agent_kernel::agent::turn_control::RunPhase::Waiting
            })
            .await
            .expect("the run reports its phases");
        let second = inbox
            .push("steer-2".to_string(), None, steer("also check the docs"))
            .await;
        if second.is_ok() {
            answered_rx
                .recv()
                .await
                .expect("the second steer is answered");
        }
        config.emit_event(
            &session_id,
            AgentEventKind::DelegationCompleted {
                delegation_id,
                result: Some("delegate-result".to_string()),
            },
        );
        second
    };

    // One deadline for both: on a timeout both futures are dropped, so
    // nothing is left waiting.
    let (outcome, second) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(harness.run(), steering)
    })
    .await
    .expect("the run ends once the delegation reported");
    assert!(
        second.is_ok(),
        "a steer while the run waits is accepted: {second:?}"
    );
    assert_eq!(outcome, CycleOutcome::Completed);
    let seen = seen.lock().unwrap();
    assert!(
        seen[1].contains("also check the docs"),
        "the second steer reaches the model: {}",
        seen[1]
    );
    assert!(
        seen[2].contains("delegate-result"),
        "the result reaches the model: {}",
        seen[2]
    );
}
