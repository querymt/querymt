//! The rig of the load-snapshot tests: a session with a number of journaled runs
//! and a windowed load. Moved here from `session/load_snapshot.rs` (its test
//! module) in task 9.2 (verbatim, visibility `pub`, `super::` written as the
//! path): the tests that stay and the two that moved to
//! `acp/relocated_tests/load_snapshot_tests.rs` use one definition.

use crate::session::backend::StorageBackend;
use crate::session::load_snapshot::SessionLoadSnapshot;
use crate::session::store::SessionStore as _;

/// A local session with `runs` runs. Each run journals RunStarted,
/// PromptReceived (with the prompt's message id) and RunCompleted, and
/// stores the prompt message `prompt-{i}`. All journal events and messages
/// share `timestamp` when given.
pub async fn session_with_runs(
    f: &crate::session::run_reconcile::fixtures::Fixture,
    runs: usize,
    timestamp: Option<i64>,
) -> String {
    use crate::session::run_reconcile::fixtures::seed;
    use querymt::chat::ChatRole;
    use querymt_agent_core::events::AgentEventKind;
    use querymt_agent_core::model::{AgentMessage, MessagePart};

    let sid = f
        .storage
        .create_session(None, None, None, None)
        .await
        .unwrap()
        .public_id;
    for i in 0..runs {
        let run_id = format!("run-{i}");
        let message_id = format!("prompt-{i}");
        seed(
            &f.storage,
            &sid,
            AgentEventKind::RunStarted {
                run_id: run_id.clone(),
                origin: "interactive".into(),
            },
        )
        .await;
        seed(
            &f.storage,
            &sid,
            AgentEventKind::PromptReceived {
                slash_command: None,
                content: format!("prompt {i}"),
                message_id: Some(message_id.clone()),
            },
        )
        .await;
        seed(
            &f.storage,
            &sid,
            AgentEventKind::RunCompleted {
                run_id,
                outcome: "completed".into(),
                stop_type: None,
                reason: None,
            },
        )
        .await;
        f.storage
            .add_message(
                &sid,
                AgentMessage {
                    id: message_id,
                    session_id: sid.clone(),
                    role: ChatRole::User,
                    parts: vec![MessagePart::Prompt {
                        blocks: vec![crate::acp::protocol::ContentBlock::Text(
                            crate::acp::protocol::TextContent::new(format!("prompt {i}")),
                        )],
                    }],
                    created_at: timestamp.unwrap_or(1_000 + i as i64),
                    parent_message_id: None,
                    source_provider: None,
                    source_model: None,
                },
            )
            .await
            .unwrap();
    }
    if let Some(timestamp) = timestamp {
        f.storage
            .conn_for_test()
            .lock()
            .execute(
                "UPDATE event_journal SET timestamp = ?1 \
                 WHERE session_ref = (SELECT id FROM journal_sessions WHERE public_id = ?2)",
                rusqlite::params![timestamp, sid],
            )
            .unwrap();
    }
    sid
}

pub async fn windowed(
    f: &crate::session::run_reconcile::fixtures::Fixture,
    sid: &str,
    max_turns: usize,
) -> SessionLoadSnapshot {
    let agent = crate::agent::AgentRuntime::from_config(f.config.clone());
    crate::session::load_snapshot::load_session_snapshot_windowed(
        &agent,
        f.storage.view_store().unwrap(),
        sid,
        Some(crate::session::history_window::LoadWindow {
            max_turns,
            ..Default::default()
        }),
    )
    .await
    .unwrap()
}
