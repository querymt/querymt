//! Failure-path integration (task 9.2).
//!
//! These drive the real `run_attempt` dispatch wrapper, the ordered journal
//! (with an injectable append failure), the `EventSink` remote-relay path and
//! range-deletion rewind, all on fresh databases.

use crate::accounting::BillingBasis;
use crate::accounting::recorder::tests::Switchable;
use crate::accounting::{
    AccountingReason, AttemptOperation, AttemptPurpose, AttemptRecorder, CycleAccounting,
    SessionAccounting, run_attempt,
};
use crate::event_fanout::EventFanout;
use crate::event_sink::EventSink;
use crate::session::backend::StorageBackend;
use crate::session::projection::EventJournal;
use crate::session_event_stream::SessionEventStream;
use querymt::chat::ChatOutput;
use querymt::error::LLMError;
use querymt::providers::{BillingClass, ModelPricing};
use querymt_agent_core::accounting::samples::{sample_settlement, sample_start};
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_sqlite::session::sqlite_storage::SqliteStorage;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use tokio_util::sync::CancellationToken;

const SESSION: &str = "sess-1";

fn pricing() -> ModelPricing {
    ModelPricing {
        input: Some(3.0),
        output: Some(15.0),
        cache_read: Some(0.3),
        cache_write: Some(3.75),
        ..Default::default()
    }
}

fn basis() -> BillingBasis {
    BillingBasis {
        billing: BillingClass::Metered,
        pricing: Some(pricing()),
    }
}

fn cost() -> f64 {
    (100.0 * 3.0 + 15.0 * 15.0 + 50.0 * 0.3 + 20.0 * 3.75) / 1e6
}

fn output() -> ChatOutput {
    let mut out = ChatOutput::from_projections(
        None,
        Some("ok".into()),
        None,
        None,
        Some(querymt::chat::FinishReason::Stop),
    );
    out.usage = sample_settlement().usage;
    out
}

struct Fixture {
    op: AttemptOperation,
    accounting: Arc<SessionAccounting>,
    journal: Arc<dyn EventJournal>,
    fail: Arc<AtomicBool>,
}

async fn fixture() -> Fixture {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let fail = Arc::new(AtomicBool::new(false));
    let journal: Arc<dyn EventJournal> = Arc::new(Switchable {
        inner: storage.event_journal(),
        fail: fail.clone(),
    });
    let accounting = SessionAccounting::hydrate(SESSION, journal.clone())
        .await
        .unwrap();
    let stream = SessionEventStream::new(SESSION, journal.clone(), Arc::new(EventFanout::new()));
    let recorder = Arc::new(AttemptRecorder::with_projection(stream, accounting.clone()));
    let cycle = CycleAccounting::with_id(accounting.clone(), "cycle-1");
    let op = AttemptOperation::new(recorder, &cycle, AttemptPurpose::MainResponse, "p", "m");
    Fixture {
        op,
        accounting,
        journal,
        fail,
    }
}

async fn ledger(journal: &Arc<dyn EventJournal>) -> Vec<&'static str> {
    journal
        .load_session_stream(SESSION, None, None)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.kind {
            AgentEventKind::LlmAttemptStarted { .. } => Some("started"),
            AgentEventKind::LlmAttemptSettled { .. } => Some("settled"),
            _ => None,
        })
        .collect()
}

struct SideStream {
    chunks: Vec<querymt::chat::StreamChunk>,
    wait: bool,
    single: Option<ChatOutput>,
    tool_updates: bool,
}

#[async_trait::async_trait]
impl querymt::chat::ChatProvider for SideStream {
    fn capabilities(&self) -> querymt::chat::ChatCapabilities {
        use querymt::chat::{ChatCapabilities, GenerationOptionSupport, PromptCacheCapabilities};
        ChatCapabilities::NONE
            .with_streaming(self.single.is_none())
            .with_tool_updates(self.tool_updates)
            .with_options(GenerationOptionSupport::ALL)
            .with_prompt_cache(PromptCacheCapabilities::BREAKPOINTS.with_max_ttl_secs(3600))
    }

    async fn chat(&self, call: &querymt::chat::ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        assert_eq!(call.tools, Some(&[][..]));
        Ok(self
            .single
            .clone()
            .expect("a streaming provider must not receive a fallback call"))
    }

    async fn chat_stream(
        &self,
        call: &querymt::chat::ChatCall<'_>,
    ) -> Result<querymt::chat::ChatStream, LLMError> {
        use futures_util::{StreamExt, stream};
        assert_eq!(call.tools, Some(&[][..]));
        let finite = stream::iter(self.chunks.clone().into_iter().map(Ok));
        if self.wait {
            Ok(Box::pin(finite.chain(stream::pending())))
        } else if self
            .chunks
            .iter()
            .any(|chunk| matches!(chunk, querymt::chat::StreamChunk::Done { .. }))
        {
            Ok(Box::pin(finite))
        } else {
            Ok(Box::pin(finite.chain(stream::iter([Err(
                LLMError::ProviderError("PRIVATE-DETAIL".into()),
            )]))))
        }
    }
}

#[async_trait::async_trait]
impl querymt::completion::CompletionProvider for SideStream {
    async fn complete(
        &self,
        _: &querymt::completion::CompletionRequest,
    ) -> Result<querymt::completion::CompletionResponse, LLMError> {
        unreachable!()
    }
}

#[async_trait::async_trait]
impl querymt::embedding::EmbeddingProvider for SideStream {
    async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        unreachable!()
    }
}

impl querymt::LLMProvider for SideStream {}

#[tokio::test]
async fn count_a_concurrent_answer_once() {
    use crate::btw::{self, Outcome};
    use querymt::chat::{ChatCall, FinishReason, StreamChunk};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("side-ledger.db");
    let storage = SqliteStorage::connect(path.clone()).await.unwrap();
    let sink = EventSink::new(storage.event_journal(), Arc::new(EventFanout::new()));
    let accounting = sink.session_accounting(SESSION).await.unwrap();
    let cycle = CycleAccounting::with_id(accounting.clone(), "foreground");
    let recorder = Arc::new(AttemptRecorder::with_projection(
        sink.session_stream(SESSION),
        accounting.clone(),
    ));
    let main = AttemptOperation::new(recorder, &cycle, AttemptPurpose::MainResponse, "p", "m");
    let active = main
        .begin(crate::accounting::DispatchMode::NonStreaming, basis())
        .await
        .unwrap();
    let op = btw::operation(&sink, SESSION, "p", "m").await.unwrap();
    let trailing = querymt::Usage {
        input_tokens: 90,
        output_tokens: 2,
        ..Default::default()
    };
    let provider = SideStream {
        wait: false,
        single: None,
        tool_updates: false,
        chunks: vec![
            StreamChunk::Text("temporary answer".into()),
            StreamChunk::Done {
                finish_reason: FinishReason::Stop,
            },
            StreamChunk::Usage(trailing.clone()),
        ],
    };
    let mut visible = String::new();
    let outcome = btw::answer(
        &op,
        basis(),
        &provider,
        ChatCall::new(&[]),
        &CancellationToken::new(),
        |delta| {
            visible.push_str(&delta);
            std::future::ready(())
        },
    )
    .await;
    assert!(matches!(outcome, Outcome::Done));
    assert_eq!(visible, "temporary answer");
    assert_eq!(accounting.read(|r| r.session().unresolved_attempts), 1);
    active.settle_output(&output()).await.unwrap();
    let expected = accounting.read(|r| r.session().clone());
    assert_eq!(accounting.read(|r| r.attempt_count()), 2);
    drop((op, main, cycle, accounting, sink, storage));

    let reopened = SqliteStorage::connect(path).await.unwrap();
    let journal = reopened.event_journal();
    let events = journal
        .load_session_stream(SESSION, None, None)
        .await
        .unwrap();
    let side: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            AgentEventKind::LlmAttemptSettled { settlement }
                if settlement.attempt.purpose == AttemptPurpose::Btw =>
            {
                Some(settlement)
            }
            _ => None,
        })
        .collect();
    assert_eq!(side.len(), 1);
    assert_eq!(side[0].usage.as_ref(), Some(&trailing));
    let after = SessionAccounting::hydrate(SESSION, journal).await.unwrap();
    assert_eq!(after.read(|r| r.attempt_count()), 2);
    assert_eq!(after.read(|r| r.session().clone()), expected);
}

#[tokio::test]
async fn side_projection_reuses_the_leading_list_and_marks_only_history() {
    use crate::btw::{Key, ModelInput, Question, Request};
    use querymt::chat::{
        CacheHint, ChatOutputItem, ChatOutputProvenance, ChatRole, FinishReason, FunctionTool,
        ReasoningEffort, Tool,
    };
    use querymt_agent_core::model::{AgentMessage, MessagePart};
    use querymt_agent_core::protocol::ContentBlock;
    use querymt_agent_core::session::store::LLMConfig;

    let f = fixture().await;
    let sink = EventSink::new(f.journal, Arc::new(EventFanout::new()));
    let mut output = ChatOutput::from_projections(
        Some("thinking".into()),
        Some("latest committed reply".into()),
        None,
        None,
        Some(FinishReason::Stop),
    );
    let ChatOutputItem::Reasoning(reasoning) = &mut output.items[0] else {
        panic!("expected reasoning")
    };
    reasoning.signature = Some("fixture signature".into());
    output.provenance = Some(ChatOutputProvenance {
        provider: "p".into(),
        model: "m".into(),
        protocol: "fixture".into(),
        endpoint: "fixture".into(),
    });
    let tool = Tool {
        tool_type: "function".into(),
        function: FunctionTool {
            name: "offered".into(),
            description: "Fixture".into(),
            parameters: serde_json::json!({"type":"object"}),
            strict: None,
        },
    };
    let leading: Arc<[_]> = vec![tool.clone()].into();
    let stored = |role, part| {
        let mut message = AgentMessage::new(SESSION.into(), role);
        message.parts.push(part);
        message
    };
    let history = vec![
        stored(
            ChatRole::User,
            MessagePart::ToolBaseline {
                tools: vec![tool],
                origin: "p/m".into(),
            },
        ),
        stored(
            ChatRole::User,
            MessagePart::Text {
                content: "committed question".into(),
            },
        ),
        stored(ChatRole::Assistant, MessagePart::Output { output }),
        stored(
            ChatRole::User,
            MessagePart::ToolChange {
                added: vec![],
                removed: vec!["offered".into()],
            },
        ),
    ];
    for (remembered, records, tool_updates, model) in [
        (None, false, true, "m"),
        (Some(Arc::from([])), false, true, "m"),
        (Some(Arc::clone(&leading)), false, true, "m"),
        (Some(Arc::clone(&leading)), true, true, "m"),
        (Some(Arc::clone(&leading)), true, false, "switched"),
    ] {
        let request = Request::prepare(
            &sink,
            Question {
                key: Key {
                    session_id: SESSION.into(),
                    request_id: "side".into(),
                },
                prompt: vec![ContentBlock::from("side question")],
            },
            ModelInput {
                selected: LLMConfig {
                    id: 0,
                    name: None,
                    provider: "p".into(),
                    model: model.into(),
                    protocol: "fixture".into(),
                    endpoint: "fixture".into(),
                    params: None,
                    created_at: None,
                    updated_at: None,
                    provider_node_id: None,
                },
                provider: Arc::new(SideStream {
                    chunks: vec![],
                    wait: false,
                    single: None,
                    tool_updates,
                }),
                basis: basis(),
                reasoning_effort: Some(ReasoningEffort::High),
                max_prompt_bytes: None,
                leading_tools: remembered.clone().map(|tools| (tools, records)),
                cache_ttl_secs: 7200,
            },
            std::future::ready(Ok::<_, String>(history.clone())),
        )
        .await
        .unwrap();
        let messages = &request.messages;
        assert_eq!(messages.len(), 4 + usize::from(records && tool_updates));
        assert_eq!(messages[1].text(), "latest committed reply");
        let ChatOutputItem::Reasoning(thinking) = &messages[1].output().unwrap().items[0] else {
            panic!("expected reasoning")
        };
        assert_eq!(
            thinking.signature.is_some(),
            remembered.is_some() && model == "m"
        );
        for (index, message) in messages.iter().enumerate() {
            assert_eq!(
                message.cache,
                (index < 2).then_some(CacheHint::Ephemeral {
                    ttl_seconds: Some(3600)
                })
            );
        }
        assert!(
            messages[messages.len() - 2]
                .text()
                .contains("Do not call tools.")
        );
        assert_eq!(messages.last().unwrap().text(), "side question");
        assert_eq!(
            request.options.reasoning_effort,
            Some(ReasoningEffort::High)
        );
        assert_eq!(&*request.tools, remembered.as_deref().unwrap_or_default());
    }
}

#[tokio::test]
async fn side_tool_attempts_only_deliver_visible_text_or_a_plain_failure() {
    use crate::btw::{self, Outcome};
    use querymt::chat::{ChatCall, FinishReason, StreamChunk};
    let tool = querymt::ToolCall {
        id: "side-tool".into(),
        call_type: "function".into(),
        function: querymt::FunctionCall {
            name: "forbidden".into(),
            arguments: "{\"hidden\":true}".into(),
        },
    };
    for (streaming, text) in [
        (true, Some("visible")),
        (false, Some("visible")),
        (false, None),
    ] {
        let f = fixture().await;
        let sink = EventSink::new(f.journal.clone(), Arc::new(EventFanout::new()));
        let op = btw::operation(&sink, SESSION, "p", "m").await.unwrap();
        let usage = sample_settlement().usage.unwrap();
        let provider = SideStream {
            wait: false,
            tool_updates: false,
            single: (!streaming).then(|| {
                ChatOutput::from_projections(
                    Some("hidden reasoning".into()),
                    text.map(str::to_owned),
                    Some(vec![tool.clone()]),
                    Some(usage.clone()),
                    Some(FinishReason::ToolCalls),
                )
            }),
            chunks: vec![
                StreamChunk::Text("visible".into()),
                StreamChunk::ToolUseComplete {
                    index: 0,
                    tool_call: tool.clone(),
                    extensions: Default::default(),
                },
                StreamChunk::Done {
                    finish_reason: FinishReason::ToolCalls,
                },
                StreamChunk::Usage(usage),
            ],
        };
        let mut visible = String::new();
        let outcome = btw::answer(
            &op,
            basis(),
            &provider,
            ChatCall::new(&[]),
            &CancellationToken::new(),
            |delta| {
                visible.push_str(&delta);
                std::future::ready(())
            },
        )
        .await;
        assert_eq!(visible, text.unwrap_or_default());
        match (text, outcome) {
            (Some(_), Outcome::Done) => {}
            (None, Outcome::Failed(message)) => assert_eq!(
                message,
                "The model tried to use a tool instead of answering. Ask again."
            ),
            _ => panic!("unexpected side result"),
        }
        assert_eq!(ledger(&f.journal).await, ["started", "settled"]);
    }
}

#[tokio::test]
async fn cancellation_settles_the_attempt_instead_of_leaving_it_unresolved() {
    let f = fixture().await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = run_attempt(&f.op, basis(), &cancel, || {
        std::future::pending::<Result<ChatOutput, LLMError>>()
    })
    .await;
    assert!(matches!(result, Err(LLMError::Cancelled)));

    let totals = f.accounting.read(|r| r.session().clone());
    assert_eq!(totals.unresolved_attempts, 0, "cancel settles, never leaks");
    assert_eq!(
        totals.complete_total_usd(),
        None,
        "usage was not observed, so no complete total"
    );
    assert_eq!(ledger(&f.journal).await, vec!["started", "settled"]);
}

#[tokio::test]
async fn settlement_persistence_failure_blocks_all_further_paid_dispatch() {
    let f = fixture().await;
    let cancel = CancellationToken::new();
    let dispatched = Arc::new(AtomicU32::new(0));

    // The provider answers, but the journal goes down before settlement.
    let fail = f.fail.clone();
    let count = dispatched.clone();
    let first = run_attempt(&f.op, basis(), &cancel, || async move {
        count.fetch_add(1, Ordering::SeqCst);
        fail.store(true, Ordering::SeqCst);
        Ok(output())
    })
    .await;
    let error = first.expect_err("a storage failure is an execution error");
    assert!(error.to_string().contains("accounting failure"), "{error}");
    assert_eq!(dispatched.load(Ordering::SeqCst), 1);

    // While storage is down no further paid request may be sent.
    let count = dispatched.clone();
    let blocked = run_attempt(&f.op, basis(), &cancel, || async move {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(output())
    })
    .await;
    assert!(blocked.is_err());
    assert_eq!(
        dispatched.load(Ordering::SeqCst),
        1,
        "the provider must not be called without a durable start"
    );
    assert_eq!(ledger(&f.journal).await, vec!["started"]);

    // Recovery: the retained settlement is persisted exactly once, then the
    // next attempt proceeds.
    f.fail.store(false, Ordering::SeqCst);
    let count = dispatched.clone();
    run_attempt(&f.op, basis(), &cancel, || async move {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(output())
    })
    .await
    .unwrap();
    assert_eq!(dispatched.load(Ordering::SeqCst), 2);
    assert_eq!(
        ledger(&f.journal).await,
        vec!["started", "settled", "started", "settled"]
    );
    let totals = f.accounting.read(|r| r.session().clone());
    assert_eq!(totals.priced_attempts, 2);
    assert_eq!(totals.unresolved_attempts, 0);
    assert!((totals.known_subtotal_usd - 2.0 * cost()).abs() < 1e-12);
}

#[tokio::test]
async fn unsettled_start_after_a_crash_is_unresolved_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crash.db");
    {
        let storage = SqliteStorage::connect(path.clone()).await.unwrap();
        let journal = storage.event_journal();
        let accounting = SessionAccounting::hydrate(SESSION, journal.clone())
            .await
            .unwrap();
        let stream = SessionEventStream::new(SESSION, journal, Arc::new(EventFanout::new()));
        let recorder = AttemptRecorder::with_projection(stream, accounting);
        // Dispatched, then the process dies before settlement.
        let handle = recorder.begin(sample_start()).await.unwrap();
        std::mem::forget(handle);
    }
    let storage = SqliteStorage::connect(path).await.unwrap();
    let accounting = SessionAccounting::hydrate(SESSION, storage.event_journal())
        .await
        .unwrap();
    let totals = accounting.read(|r| r.session().clone());
    assert_eq!(totals.unresolved_attempts, 1);
    assert_eq!(totals.complete_total_usd(), None);
    assert_eq!(totals.known_subtotal_usd, 0.0, "no usage is fabricated");
    assert!(
        totals
            .reasons()
            .contains(&AccountingReason::UnresolvedAttempt)
    );
}

#[tokio::test]
async fn remote_redelivery_does_not_duplicate_the_charge() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal = storage.event_journal();
    let sink = EventSink::new(journal.clone(), Arc::new(EventFanout::new()));
    let start = AgentEventKind::LlmAttemptStarted {
        start: sample_start(),
    };
    let settled = AgentEventKind::LlmAttemptSettled {
        settlement: sample_settlement(),
    };
    let emit = |kind: AgentEventKind, seq: i64| {
        let sink = &sink;
        async move {
            sink.emit_durable_from_source(
                SESSION,
                kind,
                Some("host".into()),
                "node-1".into(),
                seq,
                None,
            )
            .await
            .unwrap()
        }
    };

    assert!(emit(start.clone(), 1).await.is_some());
    assert!(emit(settled.clone(), 2).await.is_some());
    // Replay after reconnect: the same source sequences are a journal no-op.
    assert!(emit(start.clone(), 1).await.is_none());
    assert!(emit(settled.clone(), 2).await.is_none());
    // A relay that re-sends the same attempt under new source sequences
    // (for example after the host re-numbered) is deduplicated by the
    // reducer, not charged twice.
    assert!(emit(start, 3).await.is_some());
    assert!(emit(settled, 4).await.is_some());

    assert_eq!(ledger(&journal).await.len(), 4);
    let accounting = SessionAccounting::hydrate(SESSION, journal).await.unwrap();
    let totals = accounting.read(|r| r.session().clone());
    assert_eq!(totals.priced_attempts, 1);
    assert!((totals.known_subtotal_usd - cost()).abs() < 1e-12);
    assert_eq!(totals.unresolved_attempts, 0);
}

#[tokio::test]
async fn settlement_arrives_in_a_history_chunk_and_over_the_live_relay() {
    let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
    let journal = storage.event_journal();
    let sink = EventSink::new(journal.clone(), Arc::new(EventFanout::new()));
    let start = AgentEventKind::LlmAttemptStarted {
        start: sample_start(),
    };
    let settled = AgentEventKind::LlmAttemptSettled {
        settlement: sample_settlement(),
    };
    let persist = |kind: AgentEventKind, seq: i64| {
        let sink = &sink;
        async move {
            sink.persist_durable_from_source(
                SESSION,
                kind,
                Some("host".into()),
                "node-1".into(),
                seq,
                None,
            )
            .await
            .unwrap()
        }
    };

    // Tail-first history chunk: the settlement lands before its older start.
    assert!(persist(settled.clone(), 2).await.is_some());
    // The live relay delivers the same settlement while the backfill runs.
    let relayed = sink
        .emit_durable_from_source(
            SESSION,
            settled.clone(),
            Some("host".into()),
            "node-1".into(),
            2,
            None,
        )
        .await
        .unwrap();
    assert!(
        relayed.is_none(),
        "the relayed settlement is a journal no-op"
    );
    // The backfill then fills the older range, including the start, and a
    // repeated chunk over the same range changes nothing.
    assert!(persist(start.clone(), 1).await.is_some());
    assert!(persist(start, 1).await.is_none());
    assert!(persist(settled, 2).await.is_none());

    assert_eq!(ledger(&journal).await.len(), 2);
    let accounting = SessionAccounting::hydrate(SESSION, journal).await.unwrap();
    let totals = accounting.read(|r| r.session().clone());
    assert_eq!(totals.priced_attempts, 1, "charged once");
    assert!((totals.known_subtotal_usd - cost()).abs() < 1e-12);
    assert_eq!(totals.unresolved_attempts, 0);
}

#[tokio::test]
async fn rewind_after_a_cancelled_attempt_keeps_its_incurred_state() {
    let f = fixture().await;
    let cancel = CancellationToken::new();
    run_attempt(&f.op, basis(), &cancel, || async { Ok(output()) })
        .await
        .unwrap();
    cancel.cancel();
    let _ = run_attempt(&f.op, basis(), &cancel, || {
        std::future::pending::<Result<ChatOutput, LLMError>>()
    })
    .await;
    let before = f.accounting.read(|r| r.session().clone());

    // Rewind everything the conversation recorded.
    f.journal
        .delete_session_events_from(SESSION, 0)
        .await
        .unwrap();
    let after = SessionAccounting::hydrate(SESSION, f.journal.clone())
        .await
        .unwrap()
        .read(|r| r.session().clone());
    assert_eq!(
        after, before,
        "incurred spend and uncertainty survive rewind"
    );
    assert_eq!(ledger(&f.journal).await.len(), 4);
}
