//! Context-window announcements as a client replays them (spec `model-context-window`).
//! The two tests moved here from `agent/prompt_usage_tests.rs` in task 9.2: they
//! name the ACP translation. The rig is `test_utils::prompt_usage_rig`.

use querymt_agent_kernel::test_utils::prompt_usage_rig::*;

/// The `usage_update`s a client replaying `events` receives, as `(used, size)`.
fn replayed_usage(
    session: &str,
    events: Vec<querymt_agent_core::events::AgentEvent>,
) -> Vec<(u64, u64)> {
    use querymt_agent_kernel::acp::protocol::SessionUpdate;
    crate::shared::replay_agent_events_to_session_notifications(session, events)
        .into_iter()
        .filter_map(|notification| match notification.update {
            SessionUpdate::UsageUpdate(update) => Some((update.used, update.size)),
            _ => None,
        })
        .collect()
}

/// Scenario "Fitted size announced after the model loads".
#[tokio::test]
async fn fitted_size_announced_after_the_model_loads() {
    use querymt_agent_core::events::AgentEventKind;
    let (fixture, session, _provider) =
        session_reporting(Some(24_576), 0, |_| Step::Answer(Some((1000, 200)))).await;

    prompt(&fixture, &session, "hello").await.expect("prompt");

    let events = durable_events(&fixture, &session).await;
    let announced = announced_limits(&events);
    assert_eq!(announced.len(), 1, "one announcement: {announced:?}");
    let (at, limit) = announced[0];
    assert_eq!(limit, Some(24_576));
    let first_request = events
        .iter()
        .position(|event| matches!(event.kind, AgentEventKind::LlmRequestStart { .. }))
        .expect("the run sent a request");
    assert!(at < first_request, "announced before the first request");
    assert_eq!(
        replayed_usage(&session, events),
        [(1200, 24_576)],
        "the usage update reports the announced size"
    );
}

/// A second run with the same window announces nothing, so a client that loads
/// the session between the runs, or replays it afterwards, still shows the
/// measurement and the size (scenario "Repeated announcement stores nothing").
/// A repeated event from an older journal or an older peer still keeps the
/// measurement (scenario "Repeated announcement keeps the measurement").
#[tokio::test]
async fn second_run_with_the_same_window_stores_no_repeat() {
    let (fixture, session, _provider) =
        session_reporting(Some(24_576), 0, |_| Step::Answer(Some((1000, 200)))).await;

    prompt(&fixture, &session, "one").await.expect("first run");
    prompt(&fixture, &session, "two").await.expect("second run");

    let mut events = durable_events(&fixture, &session).await;
    let announced = announced_limits(&events);
    assert_eq!(
        announced
            .iter()
            .map(|(_, limit)| *limit)
            .collect::<Vec<_>>(),
        [Some(24_576)],
        "only the first run announces"
    );
    assert_eq!(
        replayed_usage(&session, events.clone()).last(),
        Some(&(1200, 24_576)),
        "a client loading between or after the runs shows the size"
    );

    // An older journal, or an older peer, repeats the announcement.
    let repeat = events[announced[0].0].clone();
    events.push(repeat);
    let usage = replayed_usage(&session, events);
    assert_eq!(
        usage.last(),
        Some(&(1200, 24_576)),
        "a repeated event did not drop the measurement: {usage:?}"
    );
}
