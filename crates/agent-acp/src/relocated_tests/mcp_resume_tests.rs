//! The `toolsChanged` notification as a connection sends it (spec
//! `session-mcp-servers`, `session-tool-inventory`). The five tests moved here
//! from `agent/handle/mcp_resume_tests.rs` in task 9.2: `tools_changed_for` names
//! the ACP live translator. The rig is `test_utils::mcp_resume_rig`.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use querymt_agent_core::events::AgentEventKind;
use querymt_agent_kernel::test_utils::mcp_resume_rig::*;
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

#[tokio::test]
async fn no_return_route() {
    use crate::shared::{RpcMessage, handle_rpc_message};
    use serde_json::json;

    let rig = Rig::new(&[]).await;
    let owners = Default::default();
    let pending = Default::default();
    let send = |method: &str, params| {
        handle_rpc_message(
            rig.handle.as_ref(),
            &owners,
            &pending,
            "request-only",
            RpcMessage {
                jsonrpc: "2.0".into(),
                method: method.into(),
                params,
                id: Some(json!(1)),
            },
        )
    };
    let setup = || {
        json!({
            "cwd": rig.dir(),
            "mcpServers": [{"type": "acp", "name": "project", "serverId": "p7"}]
        })
    };
    let init = send("initialize", json!({"protocolVersion": 1})).await;
    assert_ne!(
        init.response.unwrap().result.unwrap()["agentCapabilities"]["mcpCapabilities"]["acp"],
        true
    );

    let session_id = rig.new_session(Vec::new()).await;
    let mut fork = setup();
    fork["sessionId"] = json!(session_id);
    let error = querymt_agent_kernel::send_agent::SendAgent::fork_session(
        rig.handle.as_ref(),
        serde_json::from_value(fork).unwrap(),
    )
    .await
    .expect_err("context-free fork must reject native MCP");
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        -32602,
        "fork must reject before session work"
    );

    for method in [
        "session/fork",
        "session/new",
        "session/load",
        "session/resume",
    ] {
        let mut params = setup();
        if method != "session/new" {
            params["sessionId"] = json!(session_id);
        }
        let output = send(method, params).await;
        assert!(output.notifications.is_empty());
        let error = output
            .response
            .unwrap()
            .error
            .expect("native setup rejected");
        assert_eq!(error["code"], -32602, "{method}: {error}");
        assert_eq!(
            error["data"], "Native MCP declarations require an initialized duplex ACP connection",
            "{method}"
        );
    }
}

#[tokio::test]
async fn provider_sends_a_reverse_request() {
    use crate::shared::{RpcMessage, handle_rpc_message};
    use serde_json::json;

    let rig = Rig::new(&[]).await;
    let owners = Default::default();
    let pending = Default::default();
    let frame = |has_id: bool| {
        let mut frame = json!({
            "jsonrpc": "2.0",
            "method": "mcp/message",
            "params": {"serverId": "p7", "requestId": "x", "method": "tools/call"}
        });
        if has_id {
            frame["id"] = json!("reverse-1");
        }
        serde_json::from_value::<RpcMessage>(frame).unwrap()
    };
    let send = |has_id| {
        handle_rpc_message(
            rig.handle.as_ref(),
            &owners,
            &pending,
            "provider",
            frame(has_id),
        )
    };
    let output = send(true).await;
    let response = output.response.unwrap();
    assert_eq!(response.id, "reverse-1");
    let error = response.error.expect("reverse request rejected");
    assert_eq!(error["code"], -32600, "wrong-direction request: {error}");
    assert!(output.notifications.is_empty());
    assert!(send(false).await.response.is_none());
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
            .ask(querymt_agent_kernel::agent::messages::SetDeniedTools {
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
