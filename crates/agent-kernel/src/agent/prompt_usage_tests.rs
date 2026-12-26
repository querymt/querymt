//! Turn usage on prompt responses (spec `acp-session-updates`, "Turn usage on
//! prompt responses").
//!
//! Every test drives `session/prompt` through the session actor with a mock
//! provider and asserts the `PromptResponse.usage` that comes back.

use crate::acp::protocol::{CancelNotification, StopReason};
use crate::send_agent::SendAgent;
use crate::test_utils::UndoTestFixture;
use crate::test_utils::prompt_usage_rig::*;
use querymt::chat::ChatCapabilities;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// A session bound to a mock provider that follows `script`. `continues` is
/// the number of times the end of a run is continued, so a run sends
/// `continues + 1` requests.
async fn session_with(
    continues: usize,
    script: impl Fn(usize) -> Step + Send + Sync + 'static,
) -> (UndoTestFixture, String, MockProvider) {
    session_reporting(None, continues, script).await
}

/// Scenario "Completed turn reports its usage".
#[tokio::test]
async fn completed_turn_reports_its_usage() {
    let (fixture, session, provider) = session_with(1, |index| match index {
        0 => Step::Answer(Some((1000, 200))),
        _ => Step::Answer(Some((500, 100))),
    })
    .await;

    let response = prompt(&fixture, &session, "hello").await.expect("prompt");

    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert_eq!(provider.requests.load(Ordering::SeqCst), 2, "two requests");
    let usage = response.usage.expect("the turn reports its usage");
    assert_eq!(usage.input_tokens, 1500);
    assert_eq!(usage.output_tokens, 300);
    assert_eq!(usage.thought_tokens, Some(0));
    assert_eq!(usage.cached_read_tokens, Some(0));
    assert_eq!(usage.cached_write_tokens, Some(0));
    assert_eq!(usage.total_tokens, 1800, "sum of every reported category");
}

/// Scenario "Turn without reported usage".
#[tokio::test]
async fn turn_without_reported_usage() {
    let (fixture, session, provider) = session_with(0, |_| Step::Answer(None)).await;

    let response = prompt(&fixture, &session, "hello").await.expect("prompt");

    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert_eq!(provider.requests.load(Ordering::SeqCst), 1);
    assert!(
        response.usage.is_none(),
        "unknown usage is omitted, not zero: {:?}",
        response.usage
    );
    let wire = serde_json::to_value(&response).expect("serializes");
    assert!(wire.get("usage").is_none(), "no usage on the wire: {wire}");
}

/// Scenario "Cancelled turn reports usage incurred so far": the first request
/// reports usage, the second hangs until the run is cancelled.
#[tokio::test]
async fn cancelled_turn_reports_usage_incurred_so_far() {
    let (fixture, session, provider) = session_with(1, |index| match index {
        0 => Step::Answer(Some((1000, 200))),
        _ => Step::Hang,
    })
    .await;

    let cancel = async {
        tokio::time::timeout(Duration::from_secs(10), provider.hung.notified())
            .await
            .expect("the second request starts");
        SendAgent::cancel(&fixture.handle, CancelNotification::new(session.clone()))
            .await
            .expect("cancel");
    };
    let (response, ()) = tokio::join!(prompt(&fixture, &session, "hello"), cancel);
    let response = response.expect("a cancelled run is not an error");

    assert_eq!(response.stop_reason, StopReason::Cancelled);
    let usage = response.usage.expect("usage incurred so far is reported");
    assert_eq!(usage.input_tokens, 1000);
    assert_eq!(usage.output_tokens, 200);
    assert_eq!(usage.total_tokens, 1200);
}

/// Scenario "Turn usage excludes earlier cycles".
#[tokio::test]
async fn turn_usage_excludes_earlier_cycles() {
    let (fixture, session, _provider) = session_with(0, |index| match index {
        0 => Step::Answer(Some((1000, 200))),
        _ => Step::Answer(Some((30, 7))),
    })
    .await;

    let first = prompt(&fixture, &session, "one").await.expect("first");
    let first = first.usage.expect("first usage");
    assert_eq!(first.input_tokens, 1000);

    let second = prompt(&fixture, &session, "two").await.expect("second");
    let second = second.usage.expect("second usage");
    assert_eq!(second.input_tokens, 30, "only the second cycle's tokens");
    assert_eq!(second.output_tokens, 7);
    assert_eq!(second.total_tokens, 37);
}

// ── Context window announcement (spec `model-context-window`) ──────────────

/// Scenario "No announcement when the provider reports none".
#[tokio::test]
async fn no_announcement_when_the_provider_reports_none() {
    let (fixture, session, _provider) = session_with(0, |_| Step::Answer(Some((1000, 200)))).await;

    prompt(&fixture, &session, "hello").await.expect("prompt");

    let events = durable_events(&fixture, &session).await;
    assert_eq!(announced_limits(&events), []);
}

/// A run whose pinned model was replaced by a model switch while it resolved
/// its model does not announce it: clients read `provider_changed` as the
/// selection, and the switch already announced the new one.
#[tokio::test]
async fn superseded_binding_is_not_announced() {
    let (fixture, session, _provider) =
        session_reporting(Some(24_576), 0, |_| Step::Answer(Some((1000, 200)))).await;
    let config = fixture.handle.config.clone();
    let pinned = config
        .provider
        .with_session(&session)
        .await
        .expect("pinned handle");
    let profile = crate::middleware::ModelProfile {
        capabilities: ChatCapabilities::NONE
            .with_context_window(std::num::NonZeroU64::new(24_576).unwrap()),
        ..Default::default()
    };

    // Still the current binding: announced.
    super::session_actor::announce_reported_window(&config, &session, &pinned, &profile).await;
    config.event_sink.session_stream(&session).flush().await;
    let before = announced_limits(&durable_events(&fixture, &session).await).len();
    assert_eq!(before, 1, "the current binding is announced");

    fixture
        .handle
        .set_session_model(crate::acp::protocol::SetSessionModelRequest::new(
            session.clone(),
            "mock/other-model",
        ))
        .await
        .expect("model switch");
    config.event_sink.session_stream(&session).flush().await;
    let after_switch = announced_limits(&durable_events(&fixture, &session).await).len();

    super::session_actor::announce_reported_window(&config, &session, &pinned, &profile).await;
    config.event_sink.session_stream(&session).flush().await;
    let events = durable_events(&fixture, &session).await;
    assert!(after_switch > before, "the switch announced the new model");
    assert_eq!(
        announced_limits(&events).len(),
        after_switch,
        "a superseded binding is not announced"
    );
}

/// When the session's control state cannot be read, the run cannot confirm its
/// binding is still current, so it does not announce.
#[tokio::test]
async fn unreadable_control_state_is_not_announced() {
    let (fixture, session, _provider) =
        session_reporting(Some(24_576), 0, |_| Step::Answer(Some((1000, 200)))).await;
    let config = fixture.handle.config.clone();
    let pinned = config
        .provider
        .with_session(&session)
        .await
        .expect("pinned handle");
    let profile = crate::middleware::ModelProfile {
        capabilities: ChatCapabilities::NONE
            .with_context_window(std::num::NonZeroU64::new(24_576).unwrap()),
        ..Default::default()
    };
    let before = announced_limits(&durable_events(&fixture, &session).await).len();

    // Without its table, the control read fails.
    fixture
        .storage
        .conn_for_test()
        .lock()
        .execute_batch("DROP TABLE session_control_states")
        .unwrap();
    assert!(
        config
            .provider
            .history_store()
            .get_session_control(&session)
            .await
            .is_err(),
        "the control state is unreadable"
    );

    super::session_actor::announce_reported_window(&config, &session, &pinned, &profile).await;
    config.event_sink.session_stream(&session).flush().await;
    let events = durable_events(&fixture, &session).await;
    assert_eq!(
        announced_limits(&events).len(),
        before,
        "an unreadable control state does not announce"
    );
}

/// Scenarios "Repeated announcement stores nothing" and "Changed window is
/// announced": announce `windows` in order on a session whose provider
/// reports 24,576, and return the limits the journal holds afterwards.
async fn announced_after(windows: &[u64]) -> Vec<Option<u64>> {
    let (fixture, session, _provider) =
        session_reporting(Some(24_576), 0, |_| Step::Answer(Some((1000, 200)))).await;
    let config = fixture.handle.config.clone();
    let pinned = config
        .provider
        .with_session(&session)
        .await
        .expect("pinned handle");
    for window in windows {
        let profile = crate::middleware::ModelProfile {
            capabilities: ChatCapabilities::NONE
                .with_context_window(std::num::NonZeroU64::new(*window).unwrap()),
            ..Default::default()
        };
        super::session_actor::announce_reported_window(&config, &session, &pinned, &profile).await;
    }
    config.event_sink.session_stream(&session).flush().await;
    announced_limits(&durable_events(&fixture, &session).await)
        .into_iter()
        .map(|(_, limit)| limit)
        .collect()
}

/// Scenario "Repeated announcement stores nothing": a second run whose provider
/// reports the same window stores and emits no `provider_changed`.
#[tokio::test]
async fn second_run_with_the_same_window_announces_nothing() {
    let (fixture, session, _provider) =
        session_reporting(Some(24_576), 0, |_| Step::Answer(Some((1000, 200)))).await;
    prompt(&fixture, &session, "one").await.expect("first run");
    let mut live = fixture.handle.config.subscribe_events();

    prompt(&fixture, &session, "two").await.expect("second run");

    let mut emitted = 0;
    while let Ok(envelope) = live.try_recv() {
        if matches!(
            envelope.kind(),
            querymt_agent_core::events::AgentEventKind::ProviderChanged { .. }
        ) {
            emitted += 1;
        }
    }
    assert_eq!(emitted, 0, "no provider_changed is emitted");
    let events = durable_events(&fixture, &session).await;
    assert_eq!(
        announced_limits(&events).len(),
        1,
        "one announcement stored"
    );
}

/// Scenario "Changed window is announced": a window that differs from the one
/// last recorded is announced once, and the same size again is not.
#[tokio::test]
async fn a_changed_window_is_announced_once() {
    assert_eq!(
        announced_after(&[24_576, 24_576, 32_768, 32_768, 24_576]).await,
        [Some(24_576), Some(32_768), Some(24_576)]
    );
}

/// A switch that recorded another limit than the reported window is followed
/// by an announcement of the window on the next run.
#[tokio::test]
async fn a_window_after_a_switch_recording_another_limit_is_announced() {
    let (fixture, session, _provider) =
        session_reporting(Some(24_576), 0, |_| Step::Answer(Some((1000, 200)))).await;
    prompt(&fixture, &session, "one").await.expect("first run");
    select_model(&fixture, &session, "mock/other-model").await;
    let before = announced_limits(&durable_events(&fixture, &session).await).len();
    assert_eq!(before, 2, "the run's window and the switch");

    prompt(&fixture, &session, "two").await.expect("second run");

    let limits = announced_limits(&durable_events(&fixture, &session).await);
    assert_eq!(limits.len(), 3, "{limits:?}");
    assert_eq!(limits.last().unwrap().1, Some(24_576));
}

/// The sequence of DEV-6: run 1 announces 24,576; after prompt 2 the user
/// switches away and back; undo to prompt 2; a new prompt prunes the journal
/// from prompt 2 on. Undo does not revert the selection, so the prune keeps
/// the switch rows and the new run compares with the selection in force: it
/// announces the reported window once, before its first model request.
#[tokio::test]
async fn run_after_a_rewind_announces_the_reported_window() {
    use querymt::chat::ChatRole;
    use querymt_agent_core::events::AgentEventKind;
    use querymt_agent_core::session::backend::StorageBackend;

    let (fixture, session, _provider) =
        session_reporting(Some(24_576), 0, |_| Step::Answer(Some((1000, 200)))).await;
    prompt(&fixture, &session, "one").await.expect("first run");
    prompt(&fixture, &session, "two").await.expect("second run");
    select_model(&fixture, &session, "mock/other-model").await;
    select_model(&fixture, &session, "mock/mock-model").await;
    let before = announced_limits(&durable_events(&fixture, &session).await).len();
    assert_eq!(before, 3, "the run's window and the two switches");

    let second_prompt = fixture
        .storage
        .session_store()
        .get_history(&session)
        .await
        .expect("history")
        .into_iter()
        .filter(|message| message.role == ChatRole::User)
        .nth(1)
        .expect("the second prompt")
        .id;
    fixture
        .undo(&session, &second_prompt)
        .await
        .expect("undo to the second prompt");
    prompt(&fixture, &session, "three")
        .await
        .expect("run after the rewind");
    fixture
        .handle
        .config
        .event_sink
        .session_stream(&session)
        .flush()
        .await;

    let events = durable_events(&fixture, &session).await;
    let last_run = events
        .iter()
        .rposition(|event| matches!(event.kind, AgentEventKind::RunStarted { .. }))
        .expect("the run after the rewind started");
    let first_request = events[last_run..]
        .iter()
        .position(|event| matches!(event.kind, AgentEventKind::LlmRequestStart { .. }))
        .map(|offset| last_run + offset)
        .expect("the run sent a request");
    let announced: Vec<_> = announced_limits(&events)
        .into_iter()
        .filter(|(index, _)| *index > last_run)
        .collect();
    assert_eq!(announced.len(), 1, "{announced:?}");
    assert_eq!(announced[0].1, Some(24_576));
    assert!(
        announced[0].0 < first_request,
        "announced before the first model request"
    );
}

/// A journal that cannot be read does not fail the run: the window is
/// announced, as before the comparison existed.
#[tokio::test]
async fn unreadable_last_selection_still_announces() {
    let (fixture, session, _provider) =
        session_reporting(Some(24_576), 0, |_| Step::Answer(Some((1000, 200)))).await;
    let config = fixture.handle.config.clone();
    let pinned = config
        .provider
        .with_session(&session)
        .await
        .expect("pinned handle");
    let profile = crate::middleware::ModelProfile {
        capabilities: ChatCapabilities::NONE
            .with_context_window(std::num::NonZeroU64::new(24_576).unwrap()),
        ..Default::default()
    };
    super::session_actor::announce_reported_window(&config, &session, &pinned, &profile).await;
    config.event_sink.session_stream(&session).flush().await;

    // The stored selection cannot be decoded; writes still work.
    fixture
        .storage
        .conn_for_test()
        .lock()
        .execute_batch(
            "UPDATE event_journal SET payload_json = '{' WHERE kind = 'provider_changed'",
        )
        .unwrap();
    assert!(
        config
            .event_sink
            .journal()
            .last_provider_changed(&session)
            .await
            .is_err(),
        "the last selection is unreadable"
    );
    super::session_actor::announce_reported_window(&config, &session, &pinned, &profile).await;

    config.event_sink.session_stream(&session).flush().await;
    let stored: i64 = fixture
        .storage
        .conn_for_test()
        .lock()
        .query_row(
            "SELECT COUNT(*) FROM event_journal WHERE kind = 'provider_changed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, 2, "the window is announced despite the read error");
}

// ── Model selection records (spec `session-journal-content`) ────────────────

async fn stored_selections(fixture: &UndoTestFixture, session: &str) -> Vec<(String, String, i64)> {
    use querymt_agent_core::events::AgentEventKind;
    fixture
        .handle
        .config
        .event_sink
        .session_stream(session)
        .flush()
        .await;
    durable_events(fixture, session)
        .await
        .into_iter()
        .filter_map(|event| match event.kind {
            AgentEventKind::ProviderChanged {
                provider,
                model,
                config_id,
                ..
            } => Some((provider, model, config_id)),
            _ => None,
        })
        .collect()
}

async fn select_model(fixture: &UndoTestFixture, session: &str, model: &str) {
    fixture
        .handle
        .set_session_model(crate::acp::protocol::SetSessionModelRequest::new(
            session.to_string(),
            model,
        ))
        .await
        .expect("model switch");
}

/// Scenarios "Switching the model is recorded" and "Re-selecting the current
/// model".
#[tokio::test]
async fn switching_the_model_is_recorded_and_reselecting_it_is_not() {
    let (fixture, session, _provider) = session_with(0, |_| Step::Answer(None)).await;
    let before = stored_selections(&fixture, &session).await;

    select_model(&fixture, &session, "mock/other-model").await;
    let switched = stored_selections(&fixture, &session).await;
    assert_eq!(switched.len(), before.len() + 1, "{switched:?}");
    assert_eq!(switched.last().unwrap().1, "other-model");

    select_model(&fixture, &session, "mock/other-model").await;
    assert_eq!(
        stored_selections(&fixture, &session).await,
        switched,
        "selecting the current model stores nothing"
    );
}

// ── Announcements and session control (one order for both) ─────────────────

/// A journal whose stream opens only after a model switch has committed: the
/// switch lands after the announcement read the session's binding and before
/// its event is written.
struct SwitchBeforeWrite {
    inner: std::sync::Arc<dyn querymt_agent_core::session::projection::EventJournal>,
    store: std::sync::Arc<dyn crate::session::store::SessionStore>,
    switched: crate::agent::session_control::SessionControlState,
}

mod switch_before_write {
    use super::SwitchBeforeWrite;
    use querymt_agent_core::events::DurableEvent;
    use querymt_agent_core::session::error::SessionResult;
    use querymt_agent_core::session::projection::{EventJournal, NewDurableEvent, SelectionRepeat};

    #[async_trait::async_trait]
    impl EventJournal for SwitchBeforeWrite {
        async fn max_session_seq(&self, session_id: &str) -> SessionResult<i64> {
            self.store
                .commit_session_control(session_id, self.switched.revision - 1, &self.switched)
                .await?;
            self.inner.max_session_seq(session_id).await
        }
        async fn append_durable(&self, event: &NewDurableEvent) -> SessionResult<DurableEvent> {
            self.inner.append_durable(event).await
        }
        async fn append_selection(
            &self,
            event: &NewDurableEvent,
            repeat: SelectionRepeat,
        ) -> SessionResult<Option<DurableEvent>> {
            self.inner.append_selection(event, repeat).await
        }
        async fn load_session_stream(
            &self,
            session_id: &str,
            after: Option<i64>,
            limit: Option<usize>,
        ) -> SessionResult<Vec<DurableEvent>> {
            self.inner
                .load_session_stream(session_id, after, limit)
                .await
        }
        async fn load_global_stream(
            &self,
            after: Option<i64>,
            limit: Option<usize>,
        ) -> SessionResult<Vec<DurableEvent>> {
            self.inner.load_global_stream(after, limit).await
        }
        async fn delete_session_events_range(
            &self,
            session_id: &str,
            from: i64,
            before: Option<i64>,
        ) -> SessionResult<usize> {
            self.inner
                .delete_session_events_range(session_id, from, before)
                .await
        }
        async fn append_durable_from_source(
            &self,
            event: &NewDurableEvent,
        ) -> SessionResult<Option<DurableEvent>> {
            self.inner.append_durable_from_source(event).await
        }
        async fn latest_source_seq(&self, id: &str, node: &str) -> SessionResult<Option<i64>> {
            self.inner.latest_source_seq(id, node).await
        }
        async fn remote_sync_cursor(&self, id: &str, node: &str) -> SessionResult<Option<i64>> {
            self.inner.remote_sync_cursor(id, node).await
        }
        async fn advance_remote_sync_cursor(
            &self,
            id: &str,
            node: &str,
            seq: i64,
            complete: bool,
        ) -> SessionResult<()> {
            self.inner
                .advance_remote_sync_cursor(id, node, seq, complete)
                .await
        }
        async fn load_remote_session_stream(
            &self,
            id: &str,
            node: &str,
        ) -> SessionResult<Vec<DurableEvent>> {
            self.inner.load_remote_session_stream(id, node).await
        }
        async fn max_stream_seq(&self, session_id: &str) -> SessionResult<i64> {
            self.inner.max_stream_seq(session_id).await
        }
    }
}

/// A switch that commits while the run's announcement waits for the session's
/// writer wins: the run's model is not recorded after it.
#[tokio::test]
async fn a_switch_during_the_announcement_wins() {
    use querymt_agent_core::session::backend::StorageBackend;

    let (fixture, session, _provider) =
        session_reporting(Some(24_576), 0, |_| Step::Answer(Some((1000, 200)))).await;
    let config = fixture.handle.config.clone();
    let store = config.provider.history_store();
    select_model(&fixture, &session, "mock/other-model").await;
    config.event_sink.session_stream(&session).flush().await;
    let before = durable_events(&fixture, &session).await.len();
    let pinned = config.provider.with_session(&session).await.unwrap();

    // The switch back to the first model.
    let current = store.get_session_control(&session).await.unwrap().unwrap();
    let params = querymt::LLMParams::new()
        .provider("mock")
        .model("mock-model");
    let first = store.create_or_get_llm_config(&params).await.unwrap();
    let mut switched = current.clone();
    switched.revision += 1;
    switched.effective_model.model_id = "mock/mock-model".into();
    switched.effective_model.model = first.model;
    switched.effective_model.llm_config_id = first.id;
    switched.set_binding(current.active_mode, switched.effective_model.clone());

    let journal = SwitchBeforeWrite {
        inner: fixture.storage.event_journal(),
        store,
        switched,
    };
    let mut context = (*config).clone();
    context.event_sink = std::sync::Arc::new(querymt_agent_services::event_sink::EventSink::new(
        std::sync::Arc::new(journal),
        std::sync::Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
    ));
    let profile = crate::middleware::ModelProfile {
        capabilities: ChatCapabilities::NONE
            .with_context_window(std::num::NonZeroU64::new(24_576).unwrap()),
        ..Default::default()
    };
    super::session_actor::announce_reported_window(&context, &session, &pinned, &profile).await;
    context.event_sink.session_stream(&session).flush().await;

    let stored = durable_events(&fixture, &session).await;
    assert_eq!(
        stored.len(),
        before,
        "the superseded model is not recorded: {:?}",
        &stored[before..]
    );
}

async fn endpoint(
    fixture: &UndoTestFixture,
    session: &str,
) -> std::sync::Arc<dyn crate::extension::SessionEndpoint> {
    crate::agent::session_registry::live_session(&fixture.handle.registry, session)
        .await
        .expect("live session")
}

/// A delegate's planning context reaches its runs when its control state
/// already exists: delegation sets the reasoning effort first.
#[tokio::test]
async fn planning_context_reaches_the_run_after_an_effort_change() {
    let (fixture, session, _provider) = session_with(0, |_| Step::Answer(None)).await;
    let endpoint = endpoint(&fixture, &session).await;
    let effort = Some(querymt::chat::ReasoningEffort::High);
    endpoint.set_reasoning_effort(effort).await.unwrap();
    endpoint
        .set_planning_context("<planning-context>the plan</planning-context>".into())
        .await
        .unwrap();

    let provider = &fixture.handle.config.provider;
    let run = provider.with_session(&session).await.unwrap();
    let params = run.llm_config().unwrap().params.clone().unwrap();
    assert!(
        params["system"].to_string().contains("the plan"),
        "the run's configuration carries the planning context: {params}"
    );
    assert_eq!(params["reasoning_effort"], "high", "the effort is kept");

    // Kept by a later effort change too.
    endpoint.set_reasoning_effort(None).await.unwrap();
    let run = provider.with_session(&session).await.unwrap();
    let params = run.llm_config().unwrap().params.clone().unwrap();
    assert!(
        params["system"].to_string().contains("the plan"),
        "{params}"
    );
}

/// A change that keeps the provider, model and node keeps the window the
/// provider reported, so clients keep their context measurement.
#[tokio::test]
async fn an_effort_change_keeps_the_reported_window() {
    let (fixture, session, _provider) =
        session_reporting(Some(24_576), 0, |_| Step::Answer(Some((1000, 200)))).await;
    prompt(&fixture, &session, "one").await.expect("run");
    let endpoint = endpoint(&fixture, &session).await;
    let effort = Some(querymt::chat::ReasoningEffort::High);
    endpoint.set_reasoning_effort(effort).await.unwrap();
    let sink = &fixture.handle.config.event_sink;
    sink.session_stream(&session).flush().await;

    let limits: Vec<_> = announced_limits(&durable_events(&fixture, &session).await)
        .into_iter()
        .map(|(_, limit)| limit)
        .collect();
    assert_eq!(limits, [Some(24_576), Some(24_576)]);
}
