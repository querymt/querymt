//! A prompt reply and its replay keep one message id. The test moved here from
//! `agent/history_consistency_tests.rs` in task 9.2: it names the ACP replay.
//! The rig is `test_utils::history_rig`.

use querymt_agent_runtime::test_utils::history_rig::*;
use querymt_agent_core::session::backend::StorageBackend;

#[tokio::test]
async fn replay_keeps_the_id() {
    use querymt_agent_runtime::acp::protocol::SessionUpdate;
    use querymt_agent_core::events::{AgentEvent, AgentEventKind};

    let run = Run::new(ScriptedProvider::new(false, |_| done(10)), Setup::default()).await;
    let response = run
        .fixture
        .prompt_to_completion(&run.session, "hello")
        .await
        .expect("run completes");
    let message_id = response_message_id(&response).expect("the response names the message");

    let durable = run
        .fixture
        .storage
        .event_journal()
        .load_session_stream(&run.session, None, None)
        .await
        .expect("durable events");
    let stored: Vec<&String> = durable
        .iter()
        .filter_map(|event| match &event.kind {
            AgentEventKind::PromptReceived {
                message_id: Some(id),
                ..
            } => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(stored, [&message_id], "the journal keeps the id");

    let replay = crate::shared::replay_agent_events_to_session_notifications(
        &run.session,
        durable.into_iter().map(AgentEvent::from),
    );
    let replayed: Vec<String> = replay
        .iter()
        .filter_map(|notification| match &notification.update {
            SessionUpdate::UserMessageChunk(chunk) => {
                chunk.message_id.as_ref().map(|id| id.to_string())
            }
            _ => None,
        })
        .collect();
    assert_eq!(replayed, [message_id]);
}
