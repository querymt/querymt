//! The cursors of a load snapshot against the cursors history replay announces.
//! The two tests moved here from `session/load_snapshot.rs` in task 9.2: they name
//! the ACP replay. The rig is `test_utils::load_snapshot_rig`.

use querymt_agent_runtime::session::backend::StorageBackend;
use querymt_agent_runtime::session::load_snapshot::{SessionLoadSnapshot, load_session_snapshot};
use querymt_agent_runtime::test_utils::load_snapshot_rig::{session_with_runs, windowed};

fn cursor_ids(snapshot: &SessionLoadSnapshot) -> Vec<String> {
    snapshot
        .cursor_updates
        .iter()
        .map(|update| update.cursor_id.to_string())
        .collect()
}

/// The cursor ids history replay announces for `events`.
fn replayed_cursor_ids(events: &[querymt_agent_core::events::AgentEvent]) -> Vec<String> {
    let capabilities = crate::shared::AcpSessionUpdateCapabilities {
        cursors: true,
        compaction: true,
        ..Default::default()
    };
    crate::shared::replay_agent_events_materialized(
        "s",
        events.to_vec(),
        &Default::default(),
        &capabilities,
    )
    .into_iter()
    .filter_map(|notification| match notification.update {
        querymt_agent_runtime::acp::protocol::SessionUpdate::CursorUpdate(update) => {
            Some(update.cursor_id.to_string())
        }
        _ => None,
    })
    .collect()
}

#[tokio::test]
async fn full_snapshot_carries_the_cursors_history_replay_announces() {
    let f = querymt_agent_runtime::session::run_reconcile::fixtures::fixture().await;
    let sid = session_with_runs(&f, 5, None).await;
    let agent = querymt_agent_runtime::agent::AgentRuntime::from_config(f.config.clone());
    let snapshot = load_session_snapshot(&agent, f.storage.view_store().unwrap(), &sid)
        .await
        .unwrap();
    let expected: Vec<String> = (0..5).map(|i| format!("m:prompt-{i}")).collect();
    assert_eq!(cursor_ids(&snapshot), expected);
    assert_eq!(
        cursor_ids(&snapshot),
        replayed_cursor_ids(&snapshot.audit.events)
    );
    let value = serde_json::to_value(&snapshot).unwrap();
    assert_eq!(value["cursorUpdates"][0]["cursorId"], "m:prompt-0");
    assert!(value["cursorUpdates"][0].get("sessionUpdate").is_none());
}

#[tokio::test]
async fn snapshot_carries_the_windows_cursors() {
    let f = querymt_agent_runtime::session::run_reconcile::fixtures::fixture().await;
    let sid = session_with_runs(&f, 30, None).await;
    let snapshot = windowed(&f, &sid, 3).await;
    let in_window: Vec<String> =
        querymt_agent_runtime::session::load_snapshot::prompt_message_ids(&snapshot.audit.events)
            .into_iter()
            .map(|id| format!("m:{id}"))
            .collect();
    assert!(!in_window.is_empty() && in_window.len() < 30);
    assert_eq!(cursor_ids(&snapshot), in_window);
    assert_eq!(
        cursor_ids(&snapshot),
        replayed_cursor_ids(&snapshot.audit.events)
    );
}
