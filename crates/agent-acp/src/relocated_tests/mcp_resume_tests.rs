//! The `toolsChanged` notification as a connection sends it (spec
//! `session-mcp-servers`, `session-tool-inventory`). The five tests moved here
//! from `agent/handle/mcp_resume_tests.rs` in task 9.2: `tools_changed_for` names
//! the ACP live translator. The rig is `test_utils::mcp_resume_rig`.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use querymt_agent_core::events::AgentEventKind;
use querymt_agent_runtime::test_utils::mcp_resume_rig::*;
use std::sync::Arc;

/// The `querymt/session/toolsChanged` notifications of `session` that the
/// connection of `events` would send, among the events received so far.
fn tools_changed_for(
    events: &mut tokio::sync::broadcast::Receiver<Arc<querymt_agent_core::events::EventEnvelope>>,
    session: &str,
) -> Vec<serde_json::Value> {
    let mut translator = crate::shared::AcpLiveEventTranslator::new();
    let mut notifications = Vec::new();
    while let Ok(event) = events.try_recv() {
        if event.session_id() == session && matches!(event.kind(), AgentEventKind::ToolsChanged) {
            notifications.extend(translator.translate_notifications(&event));
        }
    }
    notifications
}

/// Second client replaces the list: one list per session, and client A (a
/// subscriber of the session's events, mapped as its connection does)
/// receives `querymt/session/toolsChanged`.
#[cfg(unix)]
#[tokio::test]
async fn second_client_replaces_the_list() {
    let rig = Rig::new(&[]).await;
    let session = rig
        .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
        .await;
    let mut client_a = rig.config.subscribe_events();

    rig.resume(&session, vec![stdio(rig.dir(), "search", "search_tool")])
        .await
        .expect("resume");

    let tools = rig.offered(&session).await;
    assert!(has(&tools, "search_tool") && !has(&tools, "docs_tool"));
    let notifications = tools_changed_for(&mut client_a, &session);
    assert!(!notifications.is_empty(), "client A is told");
    assert_eq!(notifications[0]["method"], "querymt/session/toolsChanged");
    assert_eq!(notifications[0]["params"]["session_id"], session.as_str());
}

mod tools_changed {
    use super::*;

    /// Servers replaced through resume.
    #[cfg(unix)]
    #[tokio::test]
    async fn servers_replaced_through_resume() {
        let rig = Rig::new(&[]).await;
        let session = rig.new_session(vec![]).await;
        let mut client = rig.config.subscribe_events();

        rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await
            .expect("resume");

        let notifications = tools_changed_for(&mut client, &session);
        assert_eq!(notifications.len(), 1, "{notifications:?}");
        assert_eq!(notifications[0]["method"], "querymt/session/toolsChanged");
        assert_eq!(notifications[0]["params"]["session_id"], session.as_str());
    }

    /// Resume without a server change: nothing is reconnected, nothing is sent.
    #[cfg(unix)]
    #[tokio::test]
    async fn resume_without_a_server_change() {
        let rig = Rig::new(&[]).await;
        let session = rig
            .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await;
        let mut client = rig.config.subscribe_events();

        rig.resume(&session, vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await
            .expect("resume");

        assert_eq!(pids(rig.dir(), "docs").len(), 1, "nothing was reconnected");
        assert!(tools_changed_for(&mut client, &session).is_empty());
    }

    /// Tool settings changed between turns: the deny list changes so the
    /// second turn offers fewer tools.
    #[tokio::test]
    async fn tool_settings_changed_between_turns() {
        let rig = Rig::new(&[]).await;
        let session = rig.new_session(vec![]).await;
        let mut client = rig.config.subscribe_events();
        rig.prompt(&session, "first").await;
        assert!(
            tools_changed_for(&mut client, &session).is_empty(),
            "the first turn has no previous set"
        );
        let Some(actor) = rig
            .session_ref(&session)
            .await
            .local()
            .map(|local| local.actor().clone())
        else {
            panic!("a local session");
        };
        actor
            .ask(querymt_agent_runtime::agent::messages::SetDeniedTools {
                tools: vec!["shell".parse().unwrap()],
            })
            .await
            .expect("set the deny list");

        rig.prompt(&session, "second").await;

        assert_eq!(tools_changed_for(&mut client, &session).len(), 1);
        assert!(!has(&rig.provider.last_tools(), "shell"));
    }

    /// No change, no notification: two consecutive turns offer the same tools.
    #[cfg(unix)]
    #[tokio::test]
    async fn no_change_no_notification() {
        let rig = Rig::new(&[]).await;
        let session = rig
            .new_session(vec![stdio(rig.dir(), "docs", "docs_tool")])
            .await;
        let mut client = rig.config.subscribe_events();

        rig.prompt(&session, "first").await;
        rig.prompt(&session, "second").await;

        assert!(tools_changed_for(&mut client, &session).is_empty());
    }
}
