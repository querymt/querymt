//! The five tests of `querymt-agent-delegation` that name ACP items, moved here in
//! task 9.2 (deviations.md DEV-185, Q5): they run over a real root with the
//! built-in middleware, which this package binds (`delegation_fixtures`). Names
//! and assertions are unchanged; paths and imports changed.

use crate::delegation_fixtures::{plain_root, root_with_member_and_plans};
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_delegation::RosterHandle as _;
use querymt_agent_delegation::root_fixtures::{protocol_plans, spec};
use querymt_agent_delegation::test_utils::{DelegateBehavior, TestHarness};
use querymt_agent_runtime::agent::execution::CycleOutcome;
use querymt_agent_runtime::session::domain::DelegationStatus;
use std::sync::Arc;
use tokio::sync::Notify;

// from `root_tests.rs`
#[tokio::test]
async fn protocol_target_activity_reaches_the_parents_client() {
    use querymt_agent::acp::shared::{SessionOwnerMap, is_event_owned};
    use querymt_agent_core::events::{AgentEventKind, EventEnvelope};
    use querymt_agent_runtime::session::domain::ForkOrigin;

    let (root, _dir) = root_with_member_and_plans(&[], Some(protocol_plans("writer"))).await;

    // Subscribe the way every ACP transport does: the root's fanout only.
    let mut events = root.config.event_sink.fanout().subscribe();

    // The protocol target is built after the client subscribed.
    let roster = querymt_agent_delegation::members::roster_of(&root).expect("root has a roster");
    let member = roster.snapshot().get("writer").cloned().expect("listed");
    let member = roster.resolve(&member).expect("writer builds");
    let member = member.as_local().expect("local member").clone();

    let store = root.config.provider.history_store();
    let parent = store
        .create_session(None, None, None, None)
        .await
        .unwrap()
        .public_id;
    let child = store
        .create_session(
            None,
            None,
            Some(parent.clone()),
            Some(ForkOrigin::Delegation),
        )
        .await
        .unwrap()
        .public_id;

    // The client owns the parent session only.
    let owners = SessionOwnerMap::default();
    owners
        .lock()
        .await
        .entry(parent.clone())
        .or_default()
        .insert("conn-1".to_string());

    root.config
        .event_sink
        .emit_durable(
            &parent,
            AgentEventKind::SessionForked {
                parent_session_id: parent.clone(),
                child_session_id: child.clone(),
                target_agent_id: "writer".into(),
                origin: ForkOrigin::Delegation,
                fork_point_type:
                    querymt_agent_runtime::session::domain::ForkPointType::ProgressEntry,
                fork_point_ref: "1".into(),
                instructions: None,
                selected_model_id: None,
                selected_provider_node_id: None,
            },
        )
        .await
        .unwrap();
    // The child's activity goes through the member's own sink.
    member
        .config
        .event_sink
        .emit_durable(
            &child,
            AgentEventKind::ToolCallStart {
                tool_call_id: "call-1".into(),
                tool_name: "read_tool".into(),
                arguments: "{}".into(),
            },
        )
        .await
        .unwrap();
    member
        .config
        .event_sink
        .emit_durable(
            &child,
            AgentEventKind::AssistantMessageStored {
                content: "done".into(),
                thinking: None,
                reasoning_parts: vec![],
                message_id: None,
            },
        )
        .await
        .unwrap();

    let mut delivered = Vec::new();
    while delivered.len() < 3 {
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv())
            .await
            .expect("event arrives on the root's fanout")
            .expect("fanout open");
        if is_event_owned(&owners, "conn-1", &event).await {
            delivered.push(std::sync::Arc::unwrap_or_clone(event));
        }
    }
    let child_kinds: Vec<&AgentEventKind> = delivered
        .iter()
        .filter(|e| e.session_id() == child)
        .map(EventEnvelope::kind)
        .collect();
    assert!(
        child_kinds
            .iter()
            .any(|k| matches!(k, AgentEventKind::ToolCallStart { tool_name, .. } if tool_name == "read_tool")),
        "tool event of the child reached the parent's client"
    );
    assert!(
        child_kinds
            .iter()
            .any(|k| matches!(k, AgentEventKind::AssistantMessageStored { content, .. } if content == "done")),
        "message event of the child reached the parent's client"
    );
    // A connection that does not own the parent gets nothing.
    assert!(!is_event_owned(&owners, "conn-2", &delivered[1]).await);
    root.shutdown().await;
}

/// Changing the roster of a running root (design D9).
mod roster_changes {
    use super::*;

    #[tokio::test]
    async fn activity_of_a_member_added_after_connect_reaches_the_client() {
        use querymt_agent::acp::shared::{SessionOwnerMap, is_event_owned};
        use querymt_agent_runtime::session::domain::{ForkOrigin, ForkPointType};

        let (root, _dir, _seen) = plain_root().await;
        // The client subscribes first, the way every ACP transport does.
        let mut events = root.config.event_sink.fanout().subscribe();

        root.add_roster_member(spec("reviewer")).await.unwrap();
        let roster = querymt_agent_delegation::members::roster_of(&root)
            .unwrap()
            .clone();
        let member = roster.snapshot().get("reviewer").cloned().unwrap();
        let member = roster.resolve(&member).unwrap().as_local().unwrap().clone();

        let store = root.config.provider.history_store();
        let parent = store
            .create_session(None, None, None, None)
            .await
            .unwrap()
            .public_id;
        let child = store
            .create_session(
                None,
                None,
                Some(parent.clone()),
                Some(ForkOrigin::Delegation),
            )
            .await
            .unwrap()
            .public_id;
        let owners = SessionOwnerMap::default();
        owners
            .lock()
            .await
            .entry(parent.clone())
            .or_default()
            .insert("conn-1".to_string());

        root.config
            .event_sink
            .emit_durable(
                &parent,
                AgentEventKind::SessionForked {
                    parent_session_id: parent.clone(),
                    child_session_id: child.clone(),
                    target_agent_id: "reviewer".into(),
                    origin: ForkOrigin::Delegation,
                    fork_point_type: ForkPointType::ProgressEntry,
                    fork_point_ref: "1".into(),
                    instructions: None,
                    selected_model_id: None,
                    selected_provider_node_id: None,
                },
            )
            .await
            .unwrap();
        member
            .config
            .event_sink
            .emit_durable(
                &child,
                AgentEventKind::ToolCallStart {
                    tool_call_id: "call-1".into(),
                    tool_name: "read_tool".into(),
                    arguments: "{}".into(),
                },
            )
            .await
            .unwrap();

        let mut reached = false;
        while !reached {
            let event = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv())
                .await
                .expect("event arrives on the root's fanout")
                .expect("fanout open");
            // Every event goes through the ownership check, as in a
            // transport: the fork event is what gives the client the child.
            let owned = is_event_owned(&owners, "conn-1", &event).await;
            reached = owned
                && event.session_id() == child
                && matches!(event.kind(), AgentEventKind::ToolCallStart { .. });
        }
        root.shutdown().await;
    }
}

// from `delegation_loop_tests.rs`
#[tokio::test]
async fn client_cancels_a_running_child() {
    use querymt_agent::acp::protocol::MaybeUndefined;
    use querymt_agent::acp::protocol::{CancelNotification, StateUpdate};
    use querymt_agent_runtime::send_agent::SendAgent as _;

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut harness = TestHarness::new(
        vec![],
        DelegateBehavior::PauseBeforeLlmCall {
            entered: entered.clone(),
            release: release.clone(),
        },
    )
    .await;
    let config = harness.config.clone();
    let store = config.provider.history_store();
    let parent_session_id = harness.env.session_id.clone();
    let mut run = Box::pin(harness.run_single_delegation());
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::select! {
            outcome = &mut run => panic!("cycle ended before the child started: {outcome:?}"),
            _ = entered.notified() => {}
        }
    })
    .await
    .expect("delegated child did not start");
    let child_session_id = store
        .list_child_sessions(&parent_session_id)
        .await
        .expect("child sessions")
        .into_iter()
        .next()
        .expect("created child session");
    let delegation = store
        .list_delegations(&parent_session_id)
        .await
        .expect("list delegation")
        .into_iter()
        .find(|delegation| delegation.status == DelegationStatus::Running)
        .expect("running delegation");

    // The child is announced as running and cancellable before the client acts.
    let running = config
        .event_sink
        .live_delegation_activity(&parent_session_id)
        .into_iter()
        .find_map(|snapshot| querymt_agent_core::replay::subagent_update_from_snapshot(&snapshot))
        .expect("running child is announced");
    assert!(matches!(
        running.state,
        MaybeUndefined::Value(StateUpdate::Running(_))
    ));
    assert!(matches!(running.capabilities, MaybeUndefined::Value(_)));

    // The client cancels the child session, not the parent.
    let client_handle = querymt_agent_runtime::agent::AgentRuntime::from_config(config.clone());
    client_handle
        .cancel(CancelNotification::new(child_session_id.clone()))
        .await
        .expect("cancel running child");

    let cancelled = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let current = store
                .get_delegation(&delegation.public_id)
                .await
                .expect("delegation lookup")
                .expect("delegation");
            if current.status == DelegationStatus::Cancelled {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    release.notify_one();
    cancelled.expect("client cancel did not cancel the delegation");
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), run)
        .await
        .expect("delegation cycle did not finish after the client cancel");
    assert_eq!(outcome, CycleOutcome::Completed);

    // The cancel went through the delegation path on the parent session.
    let events = config
        .event_sink
        .journal()
        .load_session_stream(&parent_session_id, None, None)
        .await
        .expect("parent events");
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        AgentEventKind::DelegationCancelRequested { delegation_id }
            if *delegation_id == delegation.public_id
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        AgentEventKind::DelegationCancelled { delegation_id, .. }
            if *delegation_id == delegation.public_id
    )));

    // What a client that advertised `subagents` receives: the child ends
    // `idle` without the cancel capability, and the delegate tool call, which
    // ended `completed` when the delegation was accepted, ends `failed`.
    let mut translator = querymt_agent::acp::shared::AcpLiveEventTranslator::new();
    translator.set_capabilities(querymt_agent::acp::shared::AcpSessionUpdateCapabilities {
        subagents: true,
        ..Default::default()
    });
    let mut received = Vec::new();
    for event in &events {
        for (session_id, update) in translator
            .translate_event(&querymt_agent_core::events::EventEnvelope::Durable(
                event.clone(),
            ))
            .updates
        {
            received.push((
                session_id,
                serde_json::to_value(update).expect("update serializes"),
            ));
        }
    }
    let kind_of = |update: &serde_json::Value| {
        update["sessionUpdate"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let last_subagent = received
        .iter()
        .rev()
        .find(|(_, update)| kind_of(update) == "subagent_update")
        .expect("child is reported to the client");
    assert_eq!(last_subagent.0, parent_session_id);
    assert_eq!(last_subagent.1["sessionId"], child_session_id.as_str());
    assert_eq!(last_subagent.1["state"]["state"], "idle");
    assert_eq!(last_subagent.1["capabilities"], serde_json::json!(null));
    let last_call_status = received
        .iter()
        .rev()
        .find(|(_, update)| {
            kind_of(update) == "tool_call_update"
                && update["toolCallId"] == "call-1"
                && update["status"].is_string()
        })
        .map(|(_, update)| update["status"].clone());
    assert_eq!(last_call_status, Some(serde_json::json!("failed")));

    // The child's state is idle and the cancel capability is withdrawn.
    let idle = config
        .event_sink
        .fanout()
        .delegation_snapshots(std::slice::from_ref(&parent_session_id))
        .into_iter()
        .find_map(|snapshot| querymt_agent_core::replay::subagent_update_from_snapshot(&snapshot))
        .expect("child is still reported");
    assert!(matches!(
        idle.state,
        MaybeUndefined::Value(StateUpdate::Idle(_))
    ));
    assert!(matches!(idle.capabilities, MaybeUndefined::Null));
    harness.stop_harness_orchestrator();
}

// from `forwarding_tests.rs`
mod acp_shared_tests {
    use querymt_agent::acp::shared::*;
    use querymt_agent_delegation::test_utils::DelegateTestFixture;
    use querymt_agent_runtime::elicitation::ElicitationAction;
    use std::collections::HashMap;
    use std::sync::Arc;
    use tokio::sync::{Mutex, oneshot};

    #[tokio::test]
    async fn lifecycle_extensions_do_not_load_or_attach_sessions() {
        let fixture = DelegateTestFixture::new()
            .await
            .expect("create agent fixture");
        let store = fixture.planner.config.provider.history_store();
        let session = store
            .create_session(None, None, None, None)
            .await
            .expect("create stored session");
        let session_id = session.public_id;
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));

        for (method, params) in [
            (
                "querymt/session/getLifecycle",
                serde_json::json!({ "session_id": session_id }),
            ),
            (
                "querymt/session/setLifecycle",
                serde_json::json!({ "session_id": session_id, "resolved": true }),
            ),
        ] {
            let output = handle_rpc_message(
                fixture.planner.as_ref(),
                &session_owners,
                &pending_elicitations,
                "conn-lifecycle",
                RpcMessage {
                    jsonrpc: "2.0".to_string(),
                    method: method.to_string(),
                    params,
                    id: Some(serde_json::json!(1)),
                },
            )
            .await;
            assert!(
                output.response.expect("extension response").error.is_none(),
                "{method} should succeed without attaching"
            );
        }

        assert!(!session_owners.lock().await.contains_key(&session_id));
        assert!(
            fixture
                .planner
                .registry
                .lock()
                .await
                .get(&session_id)
                .is_none()
        );
    }

    #[tokio::test]
    async fn elicitation_result_routes_to_delegate_pending_map() {
        let fixture = DelegateTestFixture::new().await.unwrap();

        let elicitation_id = "delegate-elicitation-rpc".to_string();
        let (tx, rx) = oneshot::channel();
        fixture.delegate.pending_elicitations().lock().await.insert(
            elicitation_id.clone(),
            querymt_agent_runtime::elicitation::PendingElicitation::for_test(
                "delegate-session",
                tx,
            ),
        );

        let session_owners = SessionOwnerMap::default();
        let pending_elicitations = fixture.planner.pending_elicitations();

        let output = handle_rpc_message(
            fixture.planner.as_ref(),
            &session_owners,
            &pending_elicitations,
            "conn-1",
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: "elicitation_result".to_string(),
                params: serde_json::json!({
                    "elicitation_id": elicitation_id,
                    "action": "accept",
                    "content": {"selection": "allow_once"}
                }),
                id: Some(serde_json::json!(1)),
            },
        )
        .await;
        let response = output.response.expect("request should produce response");

        assert!(
            response.error.is_none(),
            "rpc should succeed: {:?}",
            response.error
        );
        let delivered = rx
            .await
            .expect("delegate elicitation should receive response");
        assert_eq!(delivered.action, ElicitationAction::Accept);
        assert_eq!(
            delivered.content,
            Some(serde_json::json!({"selection": "allow_once"}))
        );
    }
}
