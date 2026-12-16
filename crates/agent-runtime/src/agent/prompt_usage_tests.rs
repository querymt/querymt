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
