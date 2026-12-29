use super::websocket::{
    ConnectionEventState, PendingWsRequest, PendingWsRequestMap, WsServerState,
    cancel_pending_websocket_requests, deliver_claimed_websocket_elicitation,
    has_allowed_websocket_origin, is_loopback_websocket_peer, reconcile_websocket_disconnect,
    route_websocket_response, router, run_websocket_bridge, run_websocket_bridge_with_timeout,
    spawn_event_forwarders,
};
use crate::acp::client_bridge::{ClientBridgeMessage, ClientBridgeSender};
use crate::acp::protocol::{
    ContentBlock, ContentChunk, PermissionOption, PermissionOptionId, PermissionOptionKind,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionId, SessionNotification, SessionUpdate, TextContent,
    ToolCallId, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
};
use crate::elicitation::{
    ElicitationAction, PendingElicitationForm, PendingElicitationRegistration,
    insert_pending_elicitation, register_pending_elicitation,
};
use crate::events::{AgentEventKind, DurableEvent, EphemeralEvent, EventEnvelope, EventOrigin};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Request, StatusCode, header},
};
#[cfg(feature = "remote")]
use querymt_agent_mesh::RemoteMeshExt as _;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::time::{Duration, timeout};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

/// Fresh connection-scoped translator for event-forwarder test fixtures.
fn test_translator() -> Arc<std::sync::Mutex<super::shared::AcpLiveEventTranslator>> {
    Arc::new(std::sync::Mutex::new(
        super::shared::AcpLiveEventTranslator::new(),
    ))
}

#[tokio::test]
async fn standalone_websocket_uses_canonical_acp_path() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let app = router(fixture.handle);

    let canonical = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/acp/ws")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("canonical ACP WebSocket response");
    assert_ne!(canonical.status(), StatusCode::NOT_FOUND);

    let legacy = app
        .oneshot(Request::builder().uri("/ws").body(Body::empty()).unwrap())
        .await
        .expect("legacy WebSocket response");
    assert_eq!(legacy.status(), StatusCode::NOT_FOUND);
}

#[test]
fn recovery_transport_accepts_only_loopback_websocket_peers() {
    for peer in ["127.0.0.1:3000", "[::1]:3000"] {
        assert!(is_loopback_websocket_peer(Some(peer.parse().unwrap())));
    }
    assert!(!is_loopback_websocket_peer(Some(
        "192.0.2.1:3000".parse().unwrap()
    )));
    assert!(!is_loopback_websocket_peer(None));
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn plain_websocket_connections_share_the_mesh_access_contract() {
    use crate::acp::shared::QMT_NOTIFICATION_MESH_PEER_ACCESS_CHANGED;
    use crate::mesh_access::bootstrap_mesh_runtime;
    use futures_util::{SinkExt, StreamExt};
    use querymt_remote::{LanDiscovery, LanMeshConfig, MeshRuntimeConfig};
    use serde_json::{Value, json};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
    use tokio_util::task::AbortOnDropHandle;

    type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

    #[expect(
        clippy::excessive_nesting,
        reason = "baseline debt; split, do not copy"
    )]
    async fn receive(socket: &mut Socket, matches: impl Fn(&Value) -> bool) -> Value {
        timeout(Duration::from_secs(5), async {
            loop {
                if let Message::Text(text) = socket.next().await.unwrap().unwrap() {
                    let value: Value = serde_json::from_str(&text).unwrap();
                    if matches(&value) {
                        return value;
                    }
                }
            }
        })
        .await
        .expect("expected WebSocket message")
    }

    async fn call(socket: &mut Socket, id: u64, method: &str, params: Value) -> Value {
        socket
            .send(Message::Text(
                json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let response = receive(socket, |message| message["id"] == id).await;
        assert!(response.get("error").is_none(), "{method}: {response}");
        response["result"].clone()
    }

    let fixture = crate::test_utils::TestAgent::new()
        .await
        .with_extensions(querymt_agent_mesh::extension::factories());
    let mesh = bootstrap_mesh_runtime(&MeshRuntimeConfig {
        enabled: true,
        lan: Some(LanMeshConfig {
            listen: Some("/ip4/127.0.0.1/tcp/0".into()),
            discovery: LanDiscovery::None,
            directory: Default::default(),
        }),
        iroh_enabled: false,
        iroh_gso: true,
        iroh_dns: None,
        iroh_scopes: Vec::new(),
        identity_file: Some(fixture._tempdir.path().join("identity.key")),
        request_timeout: Duration::from_secs(5),
        stream_reconnect_grace: Duration::from_secs(5),
        node_name: None,
        peers: Vec::new(),
        auto_fallback: false,
        access: Default::default(),
    })
    .await
    .expect("guarded LAN mesh");
    fixture.handle.set_mesh(mesh.as_mesh_handle().clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let app = router(fixture.handle.clone());
    let _server = AbortOnDropHandle::new(tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    }));
    let (mut writer, _) = timeout(Duration::from_secs(5), connect_async(&url))
        .await
        .unwrap()
        .unwrap();
    let (mut reader, _) = timeout(Duration::from_secs(5), connect_async(&url))
        .await
        .unwrap()
        .unwrap();

    for socket in [&mut writer, &mut reader] {
        let caps = call(socket, 1, "_querymt/capabilities", json!({})).await;
        assert_eq!(caps["mesh_access_version"], 1);
        for method in [
            "nodes",
            "getPeerAccess",
            "setPeerAccess",
            "setPeerQuota",
            "resetPeerQuota",
        ] {
            assert!(
                caps["methods"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(format!("querymt/mesh/{method}")))
            );
        }
        assert!(
            caps["notifications"]
                .as_array()
                .unwrap()
                .contains(&json!(QMT_NOTIFICATION_MESH_PEER_ACCESS_CHANGED))
        );
    }

    let peer = libp2p::PeerId::random().to_string();
    let read = json!({"version":1, "peer_id":peer});
    let initial = call(&mut writer, 2, "_querymt/mesh/getPeerAccess", read.clone()).await;
    assert_eq!(initial["outgoing"]["grant"]["mode"], "none");
    let updated = call(
        &mut writer,
        3,
        "_querymt/mesh/setPeerAccess",
        json!({
            "version":1, "peer_id":peer, "expected_revision":initial["outgoing"]["revision"],
            "grant":{"mode":"custom", "sessions":true, "filesystem":false, "providers":[]}
        }),
    )
    .await;
    assert_eq!(updated["outgoing"]["grant"]["mode"], "custom");

    let hint = receive(&mut reader, |message| {
        message["method"] == QMT_NOTIFICATION_MESH_PEER_ACCESS_CHANGED
            && message["params"]["peer_id"] == peer
    })
    .await;
    assert_eq!(
        hint["params"],
        json!({"version":1,"peer_id":peer,"direction":"outgoing","reason":"policy"})
    );
    let snapshot = call(&mut reader, 2, "_querymt/mesh/getPeerAccess", read).await;
    assert_eq!(snapshot["outgoing"], updated["outgoing"]);
    let nodes = call(&mut reader, 3, "_querymt/mesh/nodes", json!({})).await;
    assert_eq!(nodes["managed_peer_ids"], json!([peer]));

    writer.close(None).await.unwrap();
    reader.close(None).await.unwrap();
    mesh.as_mesh_handle().shutdown().await;
}

#[test]
fn dashboard_websocket_origin_accepts_matching_host_and_browser_extensions() {
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:3000"));
    assert!(has_allowed_websocket_origin(&headers));

    for (origin, allowed) in [
        ("http://127.0.0.1:3000", true),
        ("https://127.0.0.1:3000", true),
        ("moz-extension://example-addon", true),
        ("chrome-extension://example-addon", true),
        ("safari-web-extension://example-addon", true),
        ("https://other.example", false),
        ("null", false),
        ("https://moz-extension.example", false),
    ] {
        headers.insert(header::ORIGIN, HeaderValue::from_static(origin));
        assert_eq!(has_allowed_websocket_origin(&headers), allowed, "{origin}");
    }
}

#[tokio::test]
async fn websocket_event_forwarder_preserves_multi_update_order() {
    use crate::acp::shared::AcpSessionUpdateCapabilities;

    let fixture = crate::test_utils::TestAgent::new().await;
    let state = WsServerState::new(fixture.handle.clone());
    let session_id = "ordered-session";
    state
        .session_owners
        .lock()
        .await
        .insert(session_id.to_string(), HashSet::from(["conn".to_string()]));

    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(8);
    let cancel = CancellationToken::new();
    // A capable translator projects one event into two ordered updates.
    let translator = Arc::new(std::sync::Mutex::new(
        super::shared::AcpLiveEventTranslator::new(),
    ));
    translator
        .lock()
        .unwrap()
        .set_capabilities(AcpSessionUpdateCapabilities {
            plan_operations: false,
            notices: false,
            compaction: true,
            ..Default::default()
        });
    translator.lock().unwrap().seed_config_options(
        session_id,
        &crate::agent::session_registry::config_options(crate::agent::core::AgentMode::Build, None),
    );

    spawn_event_forwarders(
        state,
        ConnectionEventState {
            conn_id: "conn".to_string(),
            tx: wire_tx.into(),
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: cancel.clone(),
            delivery: crate::acp::delivery::ConnectionDelivery::new(None, cancel.clone()),
        },
        translator,
    );

    let publish = |seq: i64, kind: AgentEventKind| {
        EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: format!("evt-{seq}"),
            stream_seq: seq,
            timestamp: seq,
            session_id: session_id.to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind,
        })
    };

    fixture.config.event_sink.fanout().publish(publish(
        1,
        AgentEventKind::ProviderChanged {
            provider: "local".to_string(),
            model: "m".to_string(),
            config_id: 1,
            context_limit: Some(1_000),
            provider_node_id: None,
            model_id: None,
        },
    ));
    fixture.config.event_sink.fanout().publish(publish(
        2,
        AgentEventKind::CompactionEnd {
            summary: "done".to_string(),
            summary_len: 4,
            compaction_id: Some("c-1".to_string()),
            context_tokens: Some(10),
        },
    ));

    // A model change first tells the client its context measurement is stale.
    let invalidated: serde_json::Value = serde_json::from_str(
        &timeout(Duration::from_secs(2), wire_rx.recv())
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        invalidated["params"]["update"]["sessionUpdate"],
        "session_info_update"
    );
    assert_eq!(
        invalidated["params"]["update"]["_meta"]["querymt"]["contextInvalidated"],
        true
    );
    let model: serde_json::Value = serde_json::from_str(
        &timeout(Duration::from_secs(2), wire_rx.recv())
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        model["params"]["update"]["sessionUpdate"],
        "config_option_update"
    );
    let options = model["params"]["update"]["configOptions"]
        .as_array()
        .unwrap();
    assert_eq!(
        options.len(),
        3,
        "wire updates replace the complete configuration"
    );
    assert_eq!(
        options
            .iter()
            .find(|option| option["id"] == "model")
            .unwrap()["currentValue"],
        "local/m"
    );
    let first: serde_json::Value = serde_json::from_str(
        &timeout(Duration::from_secs(2), wire_rx.recv())
            .await
            .expect("first update")
            .expect("wire open"),
    )
    .unwrap();
    let second: serde_json::Value = serde_json::from_str(
        &timeout(Duration::from_secs(2), wire_rx.recv())
            .await
            .expect("second update")
            .expect("wire open"),
    )
    .unwrap();

    assert_eq!(
        first["params"]["update"]["sessionUpdate"],
        "compaction_update"
    );
    assert_eq!(second["params"]["update"]["sessionUpdate"], "usage_update");
    assert_eq!(second["params"]["update"]["used"], 10);
}

/// A connection that falls behind the live buffer must recover the missed
/// durable updates from the journal and keep receiving later ones, in order.
/// Regression for the forwarder exiting on `RecvError::Lagged`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn websocket_event_forwarder_recovers_from_broadcast_lag_in_order() {
    const TOTAL: usize = 1_400; // more than the 1024-slot live buffer

    let fixture = crate::test_utils::TestAgent::new().await;
    let state = WsServerState::new(fixture.handle.clone());
    let session_id = "lagging-session";
    state
        .session_owners
        .lock()
        .await
        .insert(session_id.to_string(), HashSet::from(["conn".to_string()]));

    // A one-slot wire that nobody drains yet blocks the forwarder on its
    // second notification while the session keeps producing events.
    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(1);
    let cancel = CancellationToken::new();
    spawn_event_forwarders(
        state,
        ConnectionEventState {
            conn_id: "conn".to_string(),
            tx: wire_tx.into(),
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: cancel.clone(),
            delivery: crate::acp::delivery::ConnectionDelivery::new(
                Some(fixture.config.event_sink.journal().clone()),
                cancel.clone(),
            ),
        },
        Arc::new(std::sync::Mutex::new(
            super::shared::AcpLiveEventTranslator::new(),
        )),
    );

    let stream = fixture.config.event_sink.session_stream(session_id);
    for n in 1..=TOTAL {
        stream.emit(AgentEventKind::AssistantMessageStored {
            content: format!("m{n}"),
            thinking: None,
            reasoning_parts: Vec::new(),
            message_id: Some(format!("id-{n}")),
        });
    }

    // Let every event be persisted and published while the forwarder is stuck.
    timeout(Duration::from_secs(20), async {
        while stream.published_tip() < TOTAL as i64 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("all events published");

    let mut received = Vec::with_capacity(TOTAL);
    while received.len() < TOTAL {
        let raw = timeout(Duration::from_secs(20), wire_rx.recv())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "forwarder stopped after {} of {TOTAL} updates",
                    received.len()
                )
            })
            .expect("wire open");
        let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        if json["method"] == super::shared::QMT_NOTIFICATION_RUNTIME_CHANGED {
            continue;
        }
        let text = json["params"]["update"]["content"]["text"]
            .as_str()
            .expect("agent message text")
            .to_string();
        received.push(text);
    }

    let expected: Vec<String> = (1..=TOTAL).map(|n| format!("m{n}")).collect();
    assert_eq!(
        received, expected,
        "every durable update arrives once, in production order"
    );

    // And the connection keeps working after the recovery.
    stream.emit(AgentEventKind::AssistantMessageStored {
        content: "after-lag".to_string(),
        thinking: None,
        reasoning_parts: Vec::new(),
        message_id: Some("id-after".to_string()),
    });
    let json = timeout(Duration::from_secs(5), async {
        loop {
            let raw = wire_rx.recv().await.expect("wire open");
            let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
            if json["method"] != super::shared::QMT_NOTIFICATION_RUNTIME_CHANGED {
                break json;
            }
        }
    })
    .await
    .expect("update after recovery");
    assert_eq!(json["params"]["update"]["content"]["text"], "after-lag");
    cancel.cancel();
}

#[tokio::test]
async fn status_consistency_lag_refreshes_ephemeral_runtime_and_cleanup() {
    use crate::control::delegation_notifications::DelegationStage;
    let (fixture, session_id) = prompt_fixture().await;
    let state = WsServerState::new(fixture.handle.clone());
    state
        .session_owners
        .lock()
        .await
        .insert(session_id.clone(), HashSet::from(["lag-observer".into()]));
    let (tx, mut rx) = mpsc::channel(1);
    let cancel = CancellationToken::new();
    let mut connection = connection_state_for_test(
        "lag-observer",
        tx,
        Default::default(),
        Arc::new(AtomicU64::new(1)),
    );
    connection.connection_cancel = cancel.clone();
    spawn_event_forwarders(state, connection, test_translator());
    let stream = fixture.config.event_sink.session_stream(&session_id);
    let delegation = crate::session::domain::Delegation {
        isolation: Default::default(),
        id: 0,
        public_id: "lag-workflow".into(),
        session_id: 0,
        task_id: None,
        target_agent_id: "coder".into(),
        objective: "observe cleanup".into(),
        objective_hash: Default::default(),
        context: None,
        constraints: None,
        expected_output: None,
        verification_spec: None,
        planning_summary: None,
        status: crate::session::domain::DelegationStatus::Requested,
        retry_count: 0,
        created_at: time::OffsetDateTime::UNIX_EPOCH,
        completed_at: None,
    };
    stream.emit(AgentEventKind::DelegationRequested {
        delegation,
        tool_call_id: None,
        batch_id: None,
        cycle_id: None,
        handoff_from: None,
    });
    stream.emit_ephemeral(AgentEventKind::DelegationStageChanged {
        delegation_id: "lag-workflow".into(),
        stage: Some(DelegationStage::Verifying),
        source_epoch: "lag-owner".into(),
    });
    stream.flush().await;
    // Wait until the bounded wire is full, then lose BOTH ephemeral final observations.
    timeout(Duration::from_secs(2), async {
        while rx.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::task::yield_now().await;
    stream.emit_ephemeral(AgentEventKind::DelegationStageChanged {
        delegation_id: "lag-workflow".into(),
        stage: None,
        source_epoch: "lag-owner".into(),
    });
    stream.emit_ephemeral(AgentEventKind::RuntimeChanged {
        runtime: fixture
            .handle
            .observe_session_runtimes(std::slice::from_ref(&session_id))
            .await
            .remove(&session_id)
            .unwrap(),
    });
    for _ in 0..2200 {
        stream.emit_ephemeral(AgentEventKind::AssistantThinkingDelta {
            content: "noise".into(),
            message_id: "lag-noise".into(),
            part_id: None,
        });
    }
    stream.flush().await;
    let mut idle = false;
    let mut cleanup = false;
    timeout(Duration::from_secs(8), async {
        while !(idle && cleanup) {
            let message: serde_json::Value =
                serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
            idle |= message["method"] == "querymt/session/runtimeChanged"
                && message["params"]["runtime"]["phase"] == "idle";
            cleanup |= message["method"] == "querymt/session/delegationUpdate"
                && message["params"]["delegationId"] == "lag-workflow"
                && message["params"]["activity"] == "historical"
                && message["params"]["sourceEpoch"] == "lag-owner";
        }
    })
    .await
    .expect("lag must refresh current runtime and cached cleanup, not only durable text");
    cancel.cancel();
}

fn elicitation_event(session_id: &str, elicitation_id: &str) -> EventEnvelope {
    EventEnvelope::Ephemeral(EphemeralEvent {
        session_seq: 0,
        session_id: session_id.to_string(),
        timestamp: 1,
        origin: EventOrigin::Local,
        source_node: None,
        kind: AgentEventKind::ElicitationRequested {
            elicitation_id: elicitation_id.to_string(),
            session_id: session_id.to_string(),
            message: "Choose one".to_string(),
            requested_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "q0": {
                        "type": "string",
                        "oneOf": [{"const": "A", "title": "A"}]
                    }
                },
                "required": ["q0"]
            }),
            source: "builtin:question".to_string(),
        },
    })
}

#[tokio::test]
async fn websocket_event_forwarder_issues_authority_only_on_capable_loopback_connection() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let state = WsServerState::new(fixture.handle.clone());
    let session_id = "authority-session";
    let elicitation_id = "authority-elicitation";
    state
        .session_owners
        .lock()
        .await
        .insert(session_id.to_string(), HashSet::from(["conn".to_string()]));
    state
        .elicitation_recovery
        .register_connection("conn".to_string(), true)
        .await;
    state
        .elicitation_recovery
        .record_client_capabilities("conn", true)
        .await;

    let (waiter_tx, _waiter_rx) = oneshot::channel();
    insert_pending_elicitation(
        &fixture.handle.pending_elicitations(),
        elicitation_id.to_string(),
        session_id.to_string(),
        waiter_tx,
    )
    .await;

    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(4);
    let cancel = CancellationToken::new();
    spawn_event_forwarders(
        state,
        ConnectionEventState {
            conn_id: "conn".to_string(),
            tx: wire_tx.into(),
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: cancel.clone(),
            delivery: crate::acp::delivery::ConnectionDelivery::new(None, cancel.clone()),
        },
        test_translator(),
    );
    fixture
        .config
        .event_sink
        .fanout()
        .publish(elicitation_event(session_id, elicitation_id));

    let authority = timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("authority notification should be sent")
        .expect("wire channel should remain open");
    let authority: serde_json::Value =
        serde_json::from_str(&authority).expect("valid authority notification");
    assert_eq!(
        authority["method"],
        crate::control::elicitation_recovery::ELICITATION_RECOVERY_AUTHORITY_NOTIFICATION
    );
    assert_eq!(authority["params"]["session_id"], session_id);
    let secret = authority["params"]["resume_authority"]
        .as_str()
        .expect("authority is a string");
    assert_eq!(secret.len(), 64);

    let request = timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("elicitation request should follow authority")
        .expect("wire channel should remain open");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&request).unwrap()["method"],
        "elicitation/create"
    );
    let snapshot =
        crate::elicitation::snapshot_pending_elicitations(&fixture.handle.pending_elicitations())
            .await;
    assert!(snapshot[0].owner_authority.is_some());
    assert_ne!(snapshot[0].owner_authority.as_deref(), Some(secret));
    cancel.cancel();
}

#[tokio::test]
async fn unauthorized_subscriber_receives_no_elicitation_content() {
    let (fixture, session) = prompt_fixture().await;
    let state = WsServerState::new(fixture.handle.clone());
    let session_id = session.as_str();
    let elicitation_id = "protected-elicitation";
    // Establish the original owner through attachment. A bare subscriber set
    // elects a fallback and would make the observer a legitimate live owner.
    for connection in ["original", "observer"] {
        let output = super::shared::handle_rpc_message(
            fixture.handle.as_ref(), &state.session_owners, &state.pending_elicitations,
            connection, super::shared::RpcMessage {
                jsonrpc: "2.0".into(), id: Some(serde_json::json!(1)), method: "session/load".into(),
                params: serde_json::json!({"sessionId": session_id, "cwd": "/tmp", "mcpServers": []}),
            },
        ).await;
        assert!(output.response.unwrap().error.is_none());
    }
    for connection_id in ["original", "observer"] {
        state
            .elicitation_recovery
            .register_connection(connection_id.to_string(), true)
            .await;
        state
            .elicitation_recovery
            .record_client_capabilities(connection_id, true)
            .await;
    }
    let (waiter_tx, _waiter_rx) = oneshot::channel();
    insert_pending_elicitation(
        &fixture.handle.pending_elicitations(),
        elicitation_id.to_string(),
        session_id.to_string(),
        waiter_tx,
    )
    .await;
    state
        .elicitation_recovery
        .issue_for_session("original", session_id, fixture.handle.as_ref())
        .await
        .expect("original connection receives recovery authority");

    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(4);
    let cancel = CancellationToken::new();
    let forwarded = Arc::new(Mutex::new(HashSet::new()));
    spawn_event_forwarders(
        state,
        ConnectionEventState {
            conn_id: "observer".to_string(),
            tx: wire_tx.into(),
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            forwarded_elicitations: forwarded.clone(),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: cancel.clone(),
            delivery: crate::acp::delivery::ConnectionDelivery::new(None, cancel.clone()),
        },
        test_translator(),
    );
    fixture
        .config
        .event_sink
        .fanout()
        .publish(elicitation_event(session_id, elicitation_id));

    assert!(
        timeout(Duration::from_millis(100), wire_rx.recv())
            .await
            .is_err()
    );
    assert!(
        forwarded.lock().await.is_empty(),
        "a denied claim must remain retryable"
    );
    cancel.cancel();
}

#[tokio::test]
async fn observer_loaded_after_prompt_cannot_capture_the_question() {
    let (fixture, session_id) = prompt_fixture().await;
    let state = WsServerState::new(fixture.handle.clone());
    for connection in ["observer", "controller"] {
        state
            .elicitation_recovery
            .register_connection(connection.into(), true)
            .await;
        state
            .elicitation_recovery
            .record_client_capabilities(connection, true)
            .await;
    }
    for (connection, method, params) in [
        (
            "observer",
            "session/load",
            serde_json::json!({"sessionId": session_id, "cwd": "/tmp", "mcpServers": []}),
        ),
        (
            "controller",
            "session/prompt",
            serde_json::json!({"sessionId": session_id, "prompt": [{"type": "text", "text": "hello"}]}),
        ),
        (
            "observer",
            "session/load",
            serde_json::json!({"sessionId": session_id, "cwd": "/tmp", "mcpServers": []}),
        ),
    ] {
        let output = super::shared::handle_rpc_message(
            fixture.handle.as_ref(),
            &state.session_owners,
            &state.pending_elicitations,
            connection,
            super::shared::RpcMessage {
                jsonrpc: "2.0".into(),
                id: Some(serde_json::json!(1)),
                method: method.into(),
                params,
            },
        )
        .await;
        assert!(
            output.response.unwrap().error.is_none(),
            "{method} must succeed"
        );
    }
    let (sender, receiver) = oneshot::channel();
    insert_pending_elicitation(
        &state.pending_elicitations,
        "question".into(),
        session_id.clone(),
        sender,
    )
    .await;
    let mut connections = Vec::new();
    for id in ["observer", "controller"] {
        let (tx, rx) = mpsc::channel(8);
        let cancel = CancellationToken::new();
        connections.push((
            ConnectionEventState {
                conn_id: id.into(),
                tx: tx.into(),
                pending_requests: Default::default(),
                forwarded_elicitations: Default::default(),
                request_counter: Arc::new(AtomicU64::new(1)),
                connection_cancel: cancel.clone(),
                delivery: crate::acp::delivery::ConnectionDelivery::new(None, cancel),
            },
            rx,
        ));
    }
    let translator = test_translator();
    // Force the observer to process the event first, instead of relying on task scheduling.
    for (connection, rx) in &mut connections {
        assert!(
            super::websocket::forward_session_event(
                &state,
                connection,
                &translator,
                std::sync::Arc::new(elicitation_event(&session_id, "question")),
            )
            .await
        );
        if connection.conn_id == "observer" {
            assert!(
                rx.try_recv().is_err(),
                "an observer must not receive authority or question content"
            );
            assert!(connection.forwarded_elicitations.lock().await.is_empty());
        }
    }
    let (controller, rx) = &mut connections[1];
    let authority: serde_json::Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
    assert_eq!(
        authority["method"],
        crate::control::elicitation_recovery::ELICITATION_RECOVERY_AUTHORITY_NOTIFICATION
    );
    let request: serde_json::Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
    assert_eq!(request["method"], "elicitation/create");
    assert!(
        route_websocket_response(
            &controller.pending_requests,
            request["id"].clone(),
            Some(serde_json::json!({"action": "accept", "content": {"q0": "A"}})),
            None,
        )
        .await
    );
    assert_eq!(
        timeout(Duration::from_secs(2), receiver)
            .await
            .unwrap()
            .unwrap()
            .action,
        ElicitationAction::Accept
    );
    for (connection, _) in connections {
        connection.connection_cancel.cancel();
    }
}

#[tokio::test]
async fn pending_question_follows_explicit_and_fallback_owner_changes() {
    for handoff in ["prompt", "disconnect", "lazy-fallback"] {
        let (fixture, session_id) = prompt_fixture().await;
        let state = WsServerState::new(fixture.handle.clone());
        for connection in ["original", "next", "observer"] {
            state
                .elicitation_recovery
                .register_connection(connection.into(), true)
                .await;
            state
                .elicitation_recovery
                .record_client_capabilities(connection, true)
                .await;
            let output = super::shared::handle_rpc_message(
                fixture.handle.as_ref(), &state.session_owners, &state.pending_elicitations,
                connection, super::shared::RpcMessage {
                    jsonrpc: "2.0".into(), id: Some(serde_json::json!(1)), method: "session/load".into(),
                    params: serde_json::json!({"sessionId": session_id, "cwd": "/tmp", "mcpServers": []}),
                },
            ).await;
            assert!(output.response.unwrap().error.is_none());
        }
        let (sender, receiver) = oneshot::channel();
        insert_pending_elicitation(
            &state.pending_elicitations,
            "pending".into(),
            session_id.clone(),
            sender,
        )
        .await;
        let authority = state
            .elicitation_recovery
            .issue_for_session("original", &session_id, &fixture.handle)
            .await
            .expect("original authority");
        let before =
            crate::elicitation::snapshot_pending_elicitations(&state.pending_elicitations).await;
        match handoff {
            "prompt" => {
                let output = super::shared::handle_rpc_message_with_context(
                    fixture.handle.as_ref(), &state.session_owners, &state.pending_elicitations,
                    "next", super::shared::RpcMessage {
                        jsonrpc: "2.0".into(), id: Some(serde_json::json!(2)), method: "session/prompt".into(),
                        params: serde_json::json!({"sessionId": session_id, "prompt": [{"type": "text", "text": "hello"}]}),
                    }, super::shared::RpcDispatchContext {
                        elicitation_recovery: Some(state.elicitation_recovery.clone()), ..Default::default()
                    },
                ).await;
                assert!(output.response.unwrap().error.is_none());
            }
            "disconnect" => {
                state
                    .elicitation_recovery
                    .remove_connection("original", &fixture.handle)
                    .await;
                reconcile_websocket_disconnect(&state, "original").await;
            }
            _ => {
                state
                    .session_owners
                    .lock()
                    .await
                    .get_mut(&session_id)
                    .unwrap()
                    .remove("original");
            }
        }
        assert!(
            state
                .session_owners
                .owns_interactions(&session_id, "next")
                .await
        );
        if handoff != "lazy-fallback" {
            assert!(
                state
                    .elicitation_recovery
                    .claim_live_delivery("next", &session_id, "pending", &fixture.handle)
                    .await
                    .is_some(),
                "{handoff}: ownership establishment must authorize the new connection"
            );
        }
        let (tx, mut rx) = mpsc::channel(8);
        let connection =
            connection_state_for_test("next", tx, Default::default(), Arc::new(AtomicU64::new(1)));
        assert!(
            super::websocket::forward_session_event(
                &state,
                &connection,
                &test_translator(),
                std::sync::Arc::new(elicitation_event(&session_id, "pending"))
            )
            .await
        );
        let request: serde_json::Value = serde_json::from_str(
            &timeout(Duration::from_secs(1), rx.recv())
                .await
                .expect("new owner receives the pending question")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            request["method"], "elicitation/create",
            "{handoff}: do not rotate the authority"
        );
        let after =
            crate::elicitation::snapshot_pending_elicitations(&state.pending_elicitations).await;
        assert_eq!(after[0].owner_authority, before[0].owner_authority);
        assert!(
            state
                .elicitation_recovery
                .claim_live_delivery("observer", &session_id, "pending", &fixture.handle)
                .await
                .is_none()
        );
        let sessions = state
            .elicitation_recovery
            .list_pending_sessions(
                "next",
                &crate::control::elicitation_recovery::ListPendingElicitationSessionsRequest {
                    version: 1,
                    resume_authority: authority,
                },
                &fixture.handle,
            )
            .await
            .unwrap();
        assert_eq!(sessions.session_ids, vec![session_id]);
        assert!(
            route_websocket_response(
                &connection.pending_requests,
                request["id"].clone(),
                Some(serde_json::json!({"action": "accept", "content": {"q0": "A"}})),
                None
            )
            .await
        );
        assert_eq!(
            timeout(Duration::from_secs(2), receiver)
                .await
                .unwrap()
                .unwrap()
                .action,
            ElicitationAction::Accept
        );
        connection.connection_cancel.cancel();
    }
}

#[tokio::test]
async fn websocket_event_forwarder_sends_native_elicitation_and_resolves_response() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let state = WsServerState::new(fixture.handle.clone());
    let session_id = "ws-session";
    let elicitation_id = "ws-elicitation";
    state
        .session_owners
        .lock()
        .await
        .insert(session_id.to_string(), HashSet::from(["conn".to_string()]));

    let (waiter_tx, waiter_rx) = oneshot::channel();
    insert_pending_elicitation(
        &fixture.handle.pending_elicitations(),
        elicitation_id.to_string(),
        session_id.to_string(),
        waiter_tx,
    )
    .await;

    let pending_requests: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(4);
    let cancel = CancellationToken::new();
    spawn_event_forwarders(
        state.clone(),
        ConnectionEventState {
            conn_id: "conn".to_string(),
            tx: wire_tx.into(),
            pending_requests: pending_requests.clone(),
            forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: cancel.clone(),
            delivery: crate::acp::delivery::ConnectionDelivery::new(None, cancel.clone()),
        },
        test_translator(),
    );

    fixture
        .config
        .event_sink
        .fanout()
        .publish(elicitation_event(session_id, elicitation_id));

    let wire = timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("native elicitation should be sent")
        .expect("wire channel should remain open");
    let value: serde_json::Value = serde_json::from_str(&wire).expect("valid JSON-RPC request");
    assert_eq!(value["method"], "elicitation/create");
    assert_eq!(value["params"]["sessionId"], session_id);
    assert_eq!(
        value["params"]["_meta"]["querymt"]["elicitation_id"],
        elicitation_id
    );

    let request_key = serde_json::to_string(&value["id"]).expect("request id key");
    let pending = pending_requests
        .lock()
        .await
        .remove(&request_key)
        .expect("response should be correlated");
    pending
        .response_tx
        .send(Ok(serde_json::json!({
            "action": "accept",
            "content": {"q0": "A"}
        })))
        .expect("response receiver should be active");

    let response = timeout(Duration::from_secs(2), waiter_rx)
        .await
        .expect("internal waiter should resolve")
        .expect("internal response channel should remain open");
    assert_eq!(response.action, ElicitationAction::Accept);
    assert_eq!(response.content, Some(serde_json::json!({"q0": "A"})));
    cancel.cancel();
}

#[tokio::test]
async fn websocket_event_forwarder_emits_owned_delegation_update() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let state = WsServerState::new(fixture.handle.clone());
    let session_id = "ws-session";
    state
        .session_owners
        .lock()
        .await
        .insert(session_id.to_string(), HashSet::from(["conn".to_string()]));

    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(4);
    let cancel = CancellationToken::new();
    spawn_event_forwarders(
        state,
        ConnectionEventState {
            conn_id: "conn".to_string(),
            tx: wire_tx.into(),
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: cancel.clone(),
            delivery: crate::acp::delivery::ConnectionDelivery::new(None, cancel.clone()),
        },
        test_translator(),
    );

    let delegation = crate::session::domain::Delegation {
        isolation: Default::default(),
        id: 0,
        public_id: "delegation-1".into(),
        session_id: 0,
        task_id: None,
        target_agent_id: "coder".into(),
        objective: "Implement it".into(),
        objective_hash: crate::hash::RapidHash::default(),
        context: None,
        constraints: None,
        expected_output: None,
        verification_spec: None,
        planning_summary: None,
        status: crate::session::domain::DelegationStatus::Requested,
        retry_count: 0,
        created_at: time::OffsetDateTime::UNIX_EPOCH,
        completed_at: None,
    };
    fixture
        .config
        .event_sink
        .fanout()
        .publish(EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: "event-1".into(),
            stream_seq: 1,
            session_id: session_id.into(),
            timestamp: 10,
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::DelegationRequested {
                delegation,
                tool_call_id: Some("call-1".into()),
                batch_id: None,
                cycle_id: None,
                handoff_from: None,
            },
        }));

    let wire = timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("delegation update should be sent")
        .expect("wire channel should remain open");
    let value: serde_json::Value = serde_json::from_str(&wire).expect("valid notification");
    assert_eq!(value["method"], "querymt/session/delegationUpdate");
    assert_eq!(value["params"]["sessionId"], session_id);
    assert_eq!(value["params"]["delegationId"], "delegation-1");
    assert_eq!(value["params"]["toolCallId"], "call-1");
    cancel.cancel();
}

#[tokio::test]
async fn loaded_session_emits_live_delegation_completion_without_reloading() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let session_id = fixture.create_session().await;
    let stream = fixture.config.event_sink.session_stream(&session_id);
    let delegation = crate::session::domain::Delegation {
        isolation: Default::default(),
        id: 0,
        public_id: "delegation-1".into(),
        session_id: 0,
        task_id: None,
        target_agent_id: "coder".into(),
        objective: "Implement it".into(),
        objective_hash: crate::hash::RapidHash::default(),
        context: None,
        constraints: None,
        expected_output: None,
        verification_spec: None,
        planning_summary: None,
        status: crate::session::domain::DelegationStatus::Requested,
        retry_count: 0,
        created_at: time::OffsetDateTime::UNIX_EPOCH,
        completed_at: None,
    };
    stream.emit(AgentEventKind::DelegationRequested {
        delegation,
        tool_call_id: Some("call-1".into()),
        batch_id: None,
        cycle_id: None,
        handoff_from: None,
    });
    stream.emit(AgentEventKind::SessionForked {
        parent_session_id: session_id.clone(),
        child_session_id: "child-1".into(),
        target_agent_id: "coder".into(),
        origin: crate::session::domain::ForkOrigin::Delegation,
        fork_point_type: crate::session::domain::ForkPointType::ProgressEntry,
        fork_point_ref: "delegation-1".into(),
        instructions: None,
        selected_model_id: None,
        selected_provider_node_id: None,
    });
    timeout(Duration::from_secs(5), async {
        while stream.published_tip() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("delegation starts before the connection is opened");

    let (mut connection, mut rx) =
        super::websocket::EmbeddedAcpConnection::open(fixture.handle.clone(), None).await;
    connection
        .receive_json(
            &serde_json::json!({
                "jsonrpc": "2.0", "id": "init", "method": "initialize",
                "params": {"protocolVersion": 1, "clientCapabilities": {
                    "_meta": {"querymt": {"sessionLoadSnapshot": {"epoch": 1}}}
                }}
            })
            .to_string(),
        )
        .await
        .unwrap();
    embedded_messages_until(&mut rx, |m| m["id"] == "init").await;
    load_embedded_session(&connection, &mut rx, &session_id).await;

    stream.emit(AgentEventKind::DelegationCompleted {
        delegation_id: "delegation-1".into(),
        result: Some("Done".into()),
    });
    let messages = embedded_messages_until(&mut rx, |m| {
        m["method"] == "querymt/session/delegationUpdate" && m["params"]["state"] == "completed"
    })
    .await;
    let update = &messages.last().unwrap()["params"];
    assert_eq!(update["sessionId"], session_id);
    assert_eq!(update["toolCallId"], "call-1");
    assert_eq!(update["childSessionId"], "child-1");
    connection.close().await;
}

#[tokio::test]
async fn websocket_event_forwarder_emits_owned_input_state() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let state = WsServerState::new(fixture.handle.clone());
    let session_id = "ws-session";
    state
        .session_owners
        .lock()
        .await
        .insert(session_id.to_string(), HashSet::from(["conn".to_string()]));

    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(4);
    let cancel = CancellationToken::new();
    spawn_event_forwarders(
        state,
        ConnectionEventState {
            conn_id: "conn".to_string(),
            tx: wire_tx.into(),
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: cancel.clone(),
            delivery: crate::acp::delivery::ConnectionDelivery::new(None, cancel.clone()),
        },
        test_translator(),
    );

    fixture
        .config
        .event_sink
        .fanout()
        .publish(EventEnvelope::Durable(DurableEvent {
            session_seq: 0,
            event_id: "input-event".into(),
            stream_seq: 1,
            session_id: session_id.into(),
            timestamp: 10,
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::InputQueued {
                input_id: "input-1".into(),
                position: 2,
                blocks: Vec::new(),
                accepted_at_ms: None,
            },
        }));

    let wire = timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("input state should be sent")
        .expect("wire channel should remain open");
    let value: serde_json::Value = serde_json::from_str(&wire).expect("valid notification");
    assert_eq!(value["method"], "querymt/session/inputState");
    assert_eq!(value["params"]["session_id"], session_id);
    assert_eq!(value["params"]["input_id"], "input-1");
    assert_eq!(value["params"]["delivery"], "queue");
    assert_eq!(value["params"]["state"], "queued");
    assert_eq!(value["params"]["position"], 2);
    cancel.cancel();
}

#[tokio::test]
async fn websocket_connections_receive_global_extension_notifications() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let state = WsServerState::new(fixture.handle.clone());
    let mut receivers = Vec::new();
    let mut cancellations = Vec::new();

    for conn_id in ["conn-a", "conn-b"] {
        let (wire_tx, wire_rx) = mpsc::channel::<String>(4);
        let cancel = CancellationToken::new();
        spawn_event_forwarders(
            state.clone(),
            ConnectionEventState {
                conn_id: conn_id.to_string(),
                tx: wire_tx.into(),
                pending_requests: Arc::new(Mutex::new(HashMap::new())),
                forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
                request_counter: Arc::new(AtomicU64::new(1)),
                connection_cancel: cancel.clone(),
                delivery: crate::acp::delivery::ConnectionDelivery::new(None, cancel.clone()),
            },
            test_translator(),
        );
        receivers.push(wire_rx);
        cancellations.push(cancel);
    }

    let params = serde_json::value::RawValue::from_string(
        serde_json::json!({"change": "created"}).to_string(),
    )
    .expect("raw params");
    fixture
        .handle
        .broadcast_ext_notification(crate::acp::protocol::ExtNotification::new(
            crate::acp::shared::QMT_NOTIFICATION_SCHEDULES_CHANGED,
            Arc::from(params),
        ));

    for receiver in &mut receivers {
        let wire = timeout(Duration::from_secs(2), receiver.recv())
            .await
            .expect("notification should reach every connection")
            .expect("wire channel should remain open");
        let value: serde_json::Value = serde_json::from_str(&wire).expect("valid notification");
        assert_eq!(value["method"], "querymt/schedules/changed");
        assert_eq!(value["params"]["change"], "created");
    }
    for cancel in cancellations {
        cancel.cancel();
    }
}

#[tokio::test]
async fn websocket_connections_receive_model_refresh_notifications() {
    let fixture = crate::test_utils::TestAgent::new()
        .await
        .with_extensions(querymt_agent_providers::extensions());
    fixture.handle.start_extensions().await.unwrap();
    let state = WsServerState::new(fixture.handle.clone());
    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(4);
    let cancel = CancellationToken::new();
    spawn_event_forwarders(
        state,
        ConnectionEventState {
            conn_id: "conn".to_string(),
            tx: wire_tx.into(),
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: cancel.clone(),
            delivery: crate::acp::delivery::ConnectionDelivery::new(None, cancel.clone()),
        },
        test_translator(),
    );

    let refresh = querymt_agent_providers::model_inventory::ModelInventory::of(&fixture.handle)
        .unwrap()
        .trigger_refresh()
        .await;
    refresh.wait().await;
    let wire = timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("model refresh notification should arrive")
        .expect("wire channel should remain open");
    let value: serde_json::Value = serde_json::from_str(&wire).expect("valid notification");
    assert_eq!(value["method"], "querymt/models/changed");
    assert_eq!(value["params"]["reason"], "refresh_completed");
    cancel.cancel();
}

#[tokio::test]
async fn websocket_bridge_round_trips_permission_requests() {
    let (bridge_tx, bridge_rx) = mpsc::channel::<ClientBridgeMessage>(4);
    let bridge = ClientBridgeSender::for_connection(bridge_tx, "conn");
    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(4);
    let pending: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let bridge_task = tokio::spawn(run_websocket_bridge(
        bridge_rx,
        wire_tx,
        pending.clone(),
        Arc::new(AtomicU64::new(1)),
        "conn".to_string(),
        CancellationToken::new(),
    ));

    let request = RequestPermissionRequest::new(
        SessionId::from("session"),
        ToolCallUpdate::new(
            ToolCallId::from("tool-call"),
            ToolCallUpdateFields::new().status(ToolCallStatus::Pending),
        ),
        vec![PermissionOption::new(
            PermissionOptionId::from("allow_once"),
            "Allow once",
            PermissionOptionKind::AllowOnce,
        )],
    );
    let permission = tokio::spawn(async move { bridge.request_permission(request).await });

    let wire = timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("permission request should be sent")
        .expect("wire channel should remain open");
    let value: serde_json::Value = serde_json::from_str(&wire).expect("valid JSON-RPC request");
    assert_eq!(value["method"], "session/request_permission");
    assert_eq!(value["params"]["sessionId"], "session");
    assert_eq!(value["params"]["toolCall"]["toolCallId"], "tool-call");

    assert!(
        route_websocket_response(
            &pending,
            value["id"].clone(),
            Some(
                serde_json::to_value(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                        "allow_once",
                    )),
                ))
                .expect("response serializes"),
            ),
            None,
        )
        .await
    );
    let response = permission
        .await
        .expect("permission task should join")
        .expect("permission response should parse");
    assert!(matches!(
        response.outcome,
        RequestPermissionOutcome::Selected(selected)
            if selected.option_id.0.as_ref() == "allow_once"
    ));
    bridge_task.abort();
}

#[tokio::test]
async fn websocket_bridge_does_not_block_behind_unanswered_request() {
    let (bridge_tx, bridge_rx) = mpsc::channel::<ClientBridgeMessage>(4);
    let bridge = ClientBridgeSender::for_connection(bridge_tx, "conn");
    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(4);
    let pending: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let cancel = CancellationToken::new();
    let bridge_task = tokio::spawn(run_websocket_bridge(
        bridge_rx,
        wire_tx,
        pending,
        Arc::new(AtomicU64::new(1)),
        "conn".to_string(),
        cancel.clone(),
    ));

    let request = RequestPermissionRequest::new(
        SessionId::from("session"),
        ToolCallUpdate::new(
            ToolCallId::from("tool-call"),
            ToolCallUpdateFields::new().status(ToolCallStatus::Pending),
        ),
        vec![PermissionOption::new(
            PermissionOptionId::from("allow_once"),
            "Allow once",
            PermissionOptionKind::AllowOnce,
        )],
    );
    let permission = tokio::spawn({
        let bridge = bridge.clone();
        async move { bridge.request_permission(request).await }
    });
    let wire = timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("permission request should be sent")
        .expect("wire channel should remain open");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&wire).unwrap()["method"],
        "session/request_permission"
    );

    bridge
        .notify(SessionNotification::new(
            SessionId::from("session"),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new("update"),
            ))),
        ))
        .await
        .expect("enqueue notification");
    let wire = timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("notification should not wait for permission response")
        .expect("wire channel should remain open");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&wire).unwrap()["method"],
        "session/update"
    );
    timeout(Duration::from_secs(2), bridge.flush())
        .await
        .expect("flush should not wait for permission response")
        .expect("flush should succeed");

    cancel.cancel();
    assert!(
        timeout(Duration::from_secs(2), permission)
            .await
            .expect("permission caller should resolve on cancellation")
            .expect("permission task should join")
            .is_err()
    );
    bridge_task.abort();
}

#[tokio::test]
async fn websocket_request_timeout_cleans_pending_map_and_resolves_caller() {
    let (bridge_tx, bridge_rx) = mpsc::channel::<ClientBridgeMessage>(4);
    let bridge = ClientBridgeSender::for_connection(bridge_tx, "conn");
    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(4);
    let pending: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let bridge_task = tokio::spawn(run_websocket_bridge_with_timeout(
        bridge_rx,
        wire_tx,
        pending.clone(),
        Arc::new(AtomicU64::new(1)),
        "conn".to_string(),
        CancellationToken::new(),
        Duration::from_millis(25),
    ));

    let request = RequestPermissionRequest::new(
        SessionId::from("session"),
        ToolCallUpdate::new(
            ToolCallId::from("tool-call"),
            ToolCallUpdateFields::new().status(ToolCallStatus::Pending),
        ),
        vec![PermissionOption::new(
            PermissionOptionId::from("allow_once"),
            "Allow once",
            PermissionOptionKind::AllowOnce,
        )],
    );
    let permission = tokio::spawn(async move { bridge.request_permission(request).await });
    timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("permission request should be sent")
        .expect("wire channel should remain open");

    let error = timeout(Duration::from_secs(2), permission)
        .await
        .expect("permission request should time out")
        .expect("permission task should join")
        .expect_err("permission caller should receive an error");
    assert!(error.to_string().contains("timed out"));
    assert!(pending.lock().await.is_empty());
    bridge_task.abort();
}

#[tokio::test(start_paused = true)]
async fn websocket_elicitation_has_no_wall_clock_timeout() {
    let (bridge_tx, bridge_rx) = mpsc::channel::<ClientBridgeMessage>(4);
    let bridge = ClientBridgeSender::for_connection(bridge_tx, "conn");
    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(4);
    let pending: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let bridge_task = tokio::spawn(run_websocket_bridge_with_timeout(
        bridge_rx,
        wire_tx,
        pending.clone(),
        Arc::new(AtomicU64::new(1)),
        "conn".to_string(),
        CancellationToken::new(),
        Duration::from_millis(25),
    ));

    let elicitation = tokio::spawn(async move {
        bridge
            .elicit(
                "long-wait".to_string(),
                "session".to_string(),
                "Choose one".to_string(),
                serde_json::json!({"type": "object"}),
                "builtin:question".to_string(),
            )
            .await
    });
    let wire = wire_rx
        .recv()
        .await
        .expect("elicitation request should be sent");
    let value: serde_json::Value = serde_json::from_str(&wire).expect("valid JSON-RPC request");

    tokio::time::advance(Duration::from_secs(3 * 60 * 60)).await;
    tokio::task::yield_now().await;
    assert!(!elicitation.is_finished());
    assert_eq!(pending.lock().await.len(), 1);

    assert!(
        route_websocket_response(
            &pending,
            value["id"].clone(),
            Some(serde_json::json!({"action": "decline"})),
            None,
        )
        .await
    );
    let response = elicitation
        .await
        .expect("elicitation task should join")
        .expect("elicitation response should parse");
    assert_eq!(response.action, ElicitationAction::Decline);
    bridge_task.abort();
}

fn connection_state_for_test(
    conn_id: &str,
    tx: mpsc::Sender<String>,
    pending_requests: PendingWsRequestMap,
    request_counter: Arc<AtomicU64>,
) -> ConnectionEventState {
    ConnectionEventState {
        conn_id: conn_id.to_string(),
        tx: tx.into(),
        pending_requests,
        forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
        request_counter,
        connection_cancel: CancellationToken::new(),
        delivery: crate::acp::delivery::ConnectionDelivery::new(None, CancellationToken::new()),
    }
}

#[tokio::test]
async fn invalid_outgoing_schema_is_nonfatal_and_keeps_waiter_pending() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let recovery = crate::control::elicitation_recovery::ElicitationRecoveryRegistry::default();
    let (waiter_tx, mut waiter_rx) = oneshot::channel();
    register_pending_elicitation(
        &fixture.handle.pending_elicitations(),
        "invalid-schema".to_string(),
        PendingElicitationRegistration {
            session_id: "session".to_string(),
            form: PendingElicitationForm {
                message: "Choose".to_string(),
                requested_schema: serde_json::json!({
                    "type": "object",
                    "properties": {"choice": {"type": "object"}}
                }),
                source: "builtin:question".to_string(),
            },
            owner_authority: None,
            run_id: Some("run".to_string()),
            tool_call_id: Some("tool".to_string()),
        },
        waiter_tx,
    )
    .await;
    let claim = crate::elicitation::claim_live_elicitation_delivery(
        fixture.handle.as_ref(),
        "session",
        "invalid-schema",
        "conn",
    )
    .await
    .unwrap();
    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(1);

    // Keep the original sender alive so an empty channel reports Empty, not Disconnected.
    deliver_claimed_websocket_elicitation(
        fixture.handle.clone(),
        recovery,
        claim,
        connection_state_for_test(
            "conn",
            wire_tx.clone(),
            Arc::new(Mutex::new(HashMap::new())),
            Arc::new(AtomicU64::new(1)),
        ),
    )
    .await
    .expect("local schema rejection is not a transport failure");

    assert!(matches!(
        wire_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert!(
        fixture
            .handle
            .pending_elicitations()
            .lock()
            .await
            .contains_key("invalid-schema")
    );
    assert!(matches!(
        waiter_rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn closed_delivery_channel_is_a_transport_failure() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let (waiter_tx, mut waiter_rx) = oneshot::channel();
    insert_pending_elicitation(
        &fixture.handle.pending_elicitations(),
        "transport-failure".to_string(),
        "session".to_string(),
        waiter_tx,
    )
    .await;
    let claim = crate::elicitation::claim_live_elicitation_delivery(
        fixture.handle.as_ref(),
        "session",
        "transport-failure",
        "conn",
    )
    .await
    .unwrap();
    let (wire_tx, wire_rx) = mpsc::channel::<String>(1);
    drop(wire_rx);

    assert!(
        deliver_claimed_websocket_elicitation(
            fixture.handle.clone(),
            crate::control::elicitation_recovery::ElicitationRecoveryRegistry::default(),
            claim,
            connection_state_for_test(
                "conn",
                wire_tx,
                Arc::new(Mutex::new(HashMap::new())),
                Arc::new(AtomicU64::new(1)),
            ),
        )
        .await
        .is_err()
    );
    assert!(
        fixture
            .handle
            .pending_elicitations()
            .lock()
            .await
            .contains_key("transport-failure")
    );
    assert!(matches!(
        waiter_rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn client_error_and_malformed_response_keep_waiter_pending() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let recovery = crate::control::elicitation_recovery::ElicitationRecoveryRegistry::default();
    let (waiter_tx, mut waiter_rx) = oneshot::channel();
    register_pending_elicitation(
        &fixture.handle.pending_elicitations(),
        "retryable-question".to_string(),
        PendingElicitationRegistration {
            session_id: "session".to_string(),
            form: PendingElicitationForm {
                message: "Choose".to_string(),
                requested_schema: serde_json::json!({"type": "object", "properties": {}}),
                source: "builtin:question".to_string(),
            },
            owner_authority: None,
            run_id: Some("run".to_string()),
            tool_call_id: Some("tool".to_string()),
        },
        waiter_tx,
    )
    .await;
    let pending: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let counter = Arc::new(AtomicU64::new(1));
    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(4);

    for response_error in [true, false] {
        let claim = crate::elicitation::claim_live_elicitation_delivery(
            fixture.handle.as_ref(),
            "session",
            "retryable-question",
            "conn",
        )
        .await
        .unwrap();
        deliver_claimed_websocket_elicitation(
            fixture.handle.clone(),
            recovery.clone(),
            claim,
            connection_state_for_test("conn", wire_tx.clone(), pending.clone(), counter.clone()),
        )
        .await
        .unwrap();
        let request: serde_json::Value =
            serde_json::from_str(&wire_rx.recv().await.unwrap()).unwrap();
        if response_error {
            assert!(
                route_websocket_response(
                    &pending,
                    request["id"].clone(),
                    None,
                    Some(serde_json::json!({"code": -32000, "message": "client failed"})),
                )
                .await
            );
        } else {
            assert!(
                route_websocket_response(
                    &pending,
                    request["id"].clone(),
                    Some(serde_json::json!({"action": "unsupported"})),
                    None,
                )
                .await
            );
        }
        tokio::task::yield_now().await;
        assert!(
            fixture
                .handle
                .pending_elicitations()
                .lock()
                .await
                .contains_key("retryable-question")
        );
        assert!(matches!(
            waiter_rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
    }
}

#[tokio::test]
async fn recovered_delivery_uses_fresh_id_and_rejects_old_invalid_and_duplicate_replies() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let recovery = crate::control::elicitation_recovery::ElicitationRecoveryRegistry::default();
    let (waiter_tx, waiter_rx) = oneshot::channel();
    register_pending_elicitation(
        &fixture.handle.pending_elicitations(),
        "stable-question".to_string(),
        PendingElicitationRegistration {
            session_id: "off-screen-session".to_string(),
            form: PendingElicitationForm {
                message: "Choose".to_string(),
                requested_schema: serde_json::json!({
                    "type": "object",
                    "properties": {"choice": {"type": "string"}},
                    "required": ["choice"]
                }),
                source: "builtin:question".to_string(),
            },
            owner_authority: Some("authority".to_string()),
            run_id: Some("run".to_string()),
            tool_call_id: Some("tool".to_string()),
        },
        waiter_tx,
    )
    .await;

    let old_claim = crate::elicitation::claim_live_elicitation_delivery(
        fixture.handle.as_ref(),
        "off-screen-session",
        "stable-question",
        "old",
    )
    .await
    .unwrap();
    let new_claim = crate::elicitation::claim_pending_elicitation_deliveries(
        fixture.handle.as_ref(),
        "off-screen-session",
        None,
        "authority",
        "new",
    )
    .await
    .pop()
    .unwrap();

    let counter = Arc::new(AtomicU64::new(1));
    let old_pending: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let new_pending: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let (old_tx, mut old_rx) = mpsc::channel::<String>(8);
    let (new_tx, mut new_rx) = mpsc::channel::<String>(8);
    deliver_claimed_websocket_elicitation(
        fixture.handle.clone(),
        recovery.clone(),
        old_claim,
        connection_state_for_test("old", old_tx, old_pending.clone(), counter.clone()),
    )
    .await
    .unwrap();
    deliver_claimed_websocket_elicitation(
        fixture.handle.clone(),
        recovery.clone(),
        new_claim.clone(),
        connection_state_for_test("new", new_tx.clone(), new_pending.clone(), counter.clone()),
    )
    .await
    .unwrap();

    let old_request: serde_json::Value =
        serde_json::from_str(&old_rx.recv().await.unwrap()).unwrap();
    let new_request: serde_json::Value =
        serde_json::from_str(&new_rx.recv().await.unwrap()).unwrap();
    assert_ne!(old_request["id"], new_request["id"]);
    assert_eq!(
        old_request["params"]["_meta"]["querymt"]["elicitation_id"],
        "stable-question"
    );
    assert_eq!(
        new_request["params"]["_meta"]["querymt"]["elicitation_id"],
        "stable-question"
    );

    assert!(
        route_websocket_response(
            &old_pending,
            old_request["id"].clone(),
            Some(serde_json::json!({
                "action": "accept",
                "content": {"choice": "old"}
            })),
            None,
        )
        .await
    );
    let old_terminal: serde_json::Value =
        serde_json::from_str(&old_rx.recv().await.unwrap()).unwrap();
    assert_eq!(old_terminal["params"]["outcome"], "superseded");
    assert!(old_terminal["params"].get("content").is_none());

    assert!(
        route_websocket_response(
            &new_pending,
            new_request["id"].clone(),
            Some(serde_json::json!({
                "action": "accept",
                "content": {"choice": 42}
            })),
            None,
        )
        .await
    );
    let validation: serde_json::Value =
        serde_json::from_str(&new_rx.recv().await.unwrap()).unwrap();
    assert_eq!(
        validation["method"],
        crate::control::elicitation_recovery::ELICITATION_RECOVERY_VALIDATION_FAILED_NOTIFICATION
    );
    assert!(
        fixture
            .handle
            .pending_elicitations()
            .lock()
            .await
            .contains_key("stable-question")
    );

    // The agent re-delivers the still-pending question automatically with a
    // fresh JSON-RPC id and the same stable elicitation id.
    let retry_request: serde_json::Value =
        serde_json::from_str(&new_rx.recv().await.unwrap()).unwrap();
    assert_eq!(retry_request["method"], "elicitation/create");
    assert_ne!(retry_request["id"], new_request["id"]);
    assert_eq!(
        retry_request["params"]["_meta"]["querymt"]["elicitation_id"],
        "stable-question"
    );
    assert!(
        route_websocket_response(
            &new_pending,
            retry_request["id"].clone(),
            Some(serde_json::json!({
                "action": "accept",
                "content": {"choice": "new"}
            })),
            None,
        )
        .await
    );
    let terminal: serde_json::Value = serde_json::from_str(&new_rx.recv().await.unwrap()).unwrap();
    assert_eq!(terminal["params"]["outcome"], "accept");
    assert!(terminal["params"].get("content").is_none());
    assert_eq!(
        waiter_rx.await.unwrap().content,
        Some(serde_json::json!({"choice": "new"}))
    );
    assert!(
        !route_websocket_response(
            &new_pending,
            retry_request["id"].clone(),
            Some(serde_json::json!({"action": "decline"})),
            None,
        )
        .await
    );
}

#[tokio::test]
async fn exhausted_validation_redeliveries_cancel_the_pending_elicitation() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let recovery = crate::control::elicitation_recovery::ElicitationRecoveryRegistry::default();
    let (waiter_tx, waiter_rx) = oneshot::channel();
    register_pending_elicitation(
        &fixture.handle.pending_elicitations(),
        "never-valid".to_string(),
        PendingElicitationRegistration {
            session_id: "session".to_string(),
            form: PendingElicitationForm {
                message: "Choose".to_string(),
                requested_schema: serde_json::json!({
                    "type": "object",
                    "properties": {"choice": {"type": "string"}},
                    "required": ["choice"]
                }),
                source: "mcp:server".to_string(),
            },
            owner_authority: None,
            run_id: Some("run".to_string()),
            tool_call_id: Some("tool".to_string()),
        },
        waiter_tx,
    )
    .await;
    let claim = crate::elicitation::claim_live_elicitation_delivery(
        fixture.handle.as_ref(),
        "session",
        "never-valid",
        "conn",
    )
    .await
    .unwrap();
    let pending: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(32);
    deliver_claimed_websocket_elicitation(
        fixture.handle.clone(),
        recovery,
        claim,
        connection_state_for_test(
            "conn",
            wire_tx,
            pending.clone(),
            Arc::new(AtomicU64::new(1)),
        ),
    )
    .await
    .unwrap();

    // Initial delivery plus every permitted redelivery gets an invalid answer.
    for attempt in 0..=super::websocket::MAX_VALIDATION_REDELIVERIES {
        let request: serde_json::Value = serde_json::from_str(
            &timeout(Duration::from_secs(2), wire_rx.recv())
                .await
                .expect("request should be (re)delivered")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(request["method"], "elicitation/create", "attempt {attempt}");
        assert!(
            route_websocket_response(
                &pending,
                request["id"].clone(),
                Some(serde_json::json!({"action": "accept", "content": {"choice": 42}})),
                None,
            )
            .await
        );
        let validation: serde_json::Value = serde_json::from_str(
            &timeout(Duration::from_secs(2), wire_rx.recv())
                .await
                .expect("validation failure should be reported")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            validation["method"],
            crate::control::elicitation_recovery::ELICITATION_RECOVERY_VALIDATION_FAILED_NOTIFICATION
        );
    }

    let terminal: serde_json::Value = serde_json::from_str(
        &timeout(Duration::from_secs(2), wire_rx.recv())
            .await
            .expect("terminal notification should be sent")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        terminal["method"],
        crate::control::elicitation_recovery::ELICITATION_RECOVERY_COMPLETED_NOTIFICATION
    );
    assert_eq!(terminal["params"]["outcome"], "cancel");
    assert_eq!(
        timeout(Duration::from_secs(2), waiter_rx)
            .await
            .expect("waiting tool must be released")
            .unwrap()
            .action,
        crate::elicitation::ElicitationAction::Cancel
    );
    assert!(
        !fixture
            .handle
            .pending_elicitations()
            .lock()
            .await
            .contains_key("never-valid")
    );
}

#[tokio::test]
async fn websocket_disconnect_keeps_original_elicitation_waiter_pending() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let state = WsServerState::new(fixture.handle.clone());
    let session_id = "recoverable-session";
    let elicitation_id = "recoverable-elicitation";
    state
        .session_owners
        .lock()
        .await
        .insert(session_id.to_string(), HashSet::from(["conn".to_string()]));

    let (waiter_tx, mut waiter_rx) = oneshot::channel();
    insert_pending_elicitation(
        &fixture.handle.pending_elicitations(),
        elicitation_id.to_string(),
        session_id.to_string(),
        waiter_tx,
    )
    .await;

    let pending_requests: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(4);
    let cancel = CancellationToken::new();
    spawn_event_forwarders(
        state,
        ConnectionEventState {
            conn_id: "conn".to_string(),
            tx: wire_tx.into(),
            pending_requests: pending_requests.clone(),
            forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: cancel.clone(),
            delivery: crate::acp::delivery::ConnectionDelivery::new(None, cancel.clone()),
        },
        test_translator(),
    );
    fixture
        .config
        .event_sink
        .fanout()
        .publish(elicitation_event(session_id, elicitation_id));
    timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("elicitation request should be sent")
        .expect("wire channel should remain open");

    cancel.cancel();
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }

    assert!(
        fixture
            .handle
            .pending_elicitations()
            .lock()
            .await
            .contains_key(elicitation_id)
    );
    assert!(pending_requests.lock().await.is_empty());
    assert!(matches!(
        waiter_rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn websocket_bridge_forwards_notifications_elicitations_and_control_messages() {
    let (bridge_tx, bridge_rx) = mpsc::channel::<ClientBridgeMessage>(8);
    let bridge = ClientBridgeSender::for_connection(bridge_tx, "conn");
    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(8);
    let pending: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let bridge_task = tokio::spawn(run_websocket_bridge(
        bridge_rx,
        wire_tx,
        pending.clone(),
        Arc::new(AtomicU64::new(1)),
        "conn".to_string(),
        CancellationToken::new(),
    ));

    bridge
        .notify(SessionNotification::new(
            SessionId::from("session"),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new("update"),
            ))),
        ))
        .await
        .expect("session notification");
    let wire = timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("session notification should be sent")
        .expect("wire channel should remain open");
    let value: serde_json::Value = serde_json::from_str(&wire).expect("valid notification");
    assert_eq!(value["method"], "session/update");

    let params = serde_json::value::RawValue::from_string(
        serde_json::json!({"change": "updated"}).to_string(),
    )
    .expect("raw params");
    bridge
        .notify_ext(crate::acp::protocol::ExtNotification::new(
            "querymt/test",
            Arc::from(params),
        ))
        .await
        .expect("extension notification");
    let wire = timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("extension notification should be sent")
        .expect("wire channel should remain open");
    let value: serde_json::Value = serde_json::from_str(&wire).expect("valid notification");
    assert_eq!(value["method"], "querymt/test");
    assert_eq!(value["params"]["change"], "updated");

    bridge.flush().await.expect("flush should be acknowledged");

    let workspace =
        bridge.workspace_query(crate::workspace_query::WorkspaceQueryRequest::Diagnostics {
            uri: "file:///workspace/main.rs".to_string(),
        });
    assert_eq!(
        workspace
            .await
            .expect_err("workspace query is unsupported")
            .code,
        agent_client_protocol::ErrorCode::METHOD_NOT_FOUND
    );

    let elicitation = tokio::spawn({
        let bridge = bridge.clone();
        async move {
            bridge
                .elicit(
                    "elicitation".to_string(),
                    "session".to_string(),
                    "Choose one".to_string(),
                    serde_json::json!({
                        "type": "object",
                        "properties": {"q0": {"type": "string"}},
                        "required": ["q0"]
                    }),
                    "builtin:question".to_string(),
                )
                .await
        }
    });
    let wire = timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("elicitation request should be sent")
        .expect("wire channel should remain open");
    let value: serde_json::Value = serde_json::from_str(&wire).expect("valid JSON-RPC request");
    assert_eq!(value["method"], "elicitation/create");
    assert!(
        route_websocket_response(
            &pending,
            value["id"].clone(),
            Some(serde_json::json!({
                "action": "accept",
                "content": {"q0": "A"}
            })),
            None,
        )
        .await
    );
    let response = elicitation
        .await
        .expect("elicitation task should join")
        .expect("elicitation response should parse");
    assert_eq!(response.action, ElicitationAction::Accept);
    assert_eq!(response.content, Some(serde_json::json!({"q0": "A"})));

    bridge_task.abort();
}

#[tokio::test]
async fn authorized_recovery_rpc_discovers_and_attaches_pending_session() {
    let fixture = crate::test_utils::TestAgent::new()
        .await
        .with_extensions(vec![crate::acp::extension::factory()]);
    let state = WsServerState::new(fixture.handle.clone());
    let session_id = fixture
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            std::path::PathBuf::from("/tmp"),
        ))
        .await
        .expect("create session")
        .session_id
        .to_string();
    let elicitation_id = "recovery-rpc-elicitation";
    let (waiter_tx, _waiter_rx) = oneshot::channel();
    insert_pending_elicitation(
        &state.pending_elicitations,
        elicitation_id.to_string(),
        session_id.clone(),
        waiter_tx,
    )
    .await;

    state
        .elicitation_recovery
        .register_connection("original".to_string(), true)
        .await;
    state
        .elicitation_recovery
        .record_client_capabilities("original", true)
        .await;
    let secret = state
        .elicitation_recovery
        .issue_for_session("original", &session_id, state.agent.as_ref())
        .await
        .expect("issue original authority");
    state
        .elicitation_recovery
        .register_connection("replacement".to_string(), true)
        .await;
    state
        .elicitation_recovery
        .record_client_capabilities("replacement", true)
        .await;

    let (bridge_tx, mut bridge_rx) = mpsc::channel(4);
    let bridge = ClientBridgeSender::for_connection(bridge_tx, "replacement");
    tokio::spawn(async move { while bridge_rx.recv().await.is_some() {} });
    let (wire_tx, mut wire_rx) = mpsc::channel(4);
    let context = crate::acp::shared::RpcDispatchContext {
        session_hooks: None,
        session_bridge: Some(bridge),
        elicitation_recovery: Some(state.elicitation_recovery.clone()),
        translator: None,
        session_load: None,
        delivery: None,
    };

    for (id, method, params) in [
        (
            1,
            crate::control::elicitation_recovery::ELICITATION_RECOVERY_LIST_PENDING_METHOD,
            serde_json::json!({"version": 1, "resume_authority": secret.clone()}),
        ),
        (
            2,
            crate::control::elicitation_recovery::ELICITATION_RECOVERY_ATTACH_METHOD,
            serde_json::json!({
                "version": 1,
                "session_id": session_id.clone(),
                "resume_authority": secret.clone()
            }),
        ),
    ] {
        crate::acp::shared::dispatch_rpc_message_with_context(
            crate::acp::shared::RpcDispatchState {
                agent: fixture.handle.clone(),
                session_owners: state.session_owners.clone(),
                pending_elicitations: state.pending_elicitations.clone(),
                conn_id: "replacement".to_string(),
                tx: wire_tx.clone(),
            },
            crate::acp::shared::RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: method.to_string(),
                params,
                id: Some(serde_json::json!(id)),
            },
            context.clone(),
        )
        .await;
        let response = timeout(Duration::from_secs(2), wire_rx.recv())
            .await
            .expect("recovery RPC should respond")
            .expect("wire channel should remain open");
        let response: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert!(response.get("error").is_none(), "response={response}");
        if id == 1 {
            assert_eq!(
                response["result"]["session_ids"],
                serde_json::json!([session_id])
            );
        } else {
            assert_eq!(response["result"]["session_id"], session_id);
            assert_eq!(
                response["result"]["elicitation_ids"],
                serde_json::json!([elicitation_id])
            );
        }
    }

    assert_eq!(
        state.session_owners.lock().await.get(&session_id).cloned(),
        Some(HashSet::from(["replacement".to_string()]))
    );
}

#[tokio::test]
async fn concurrent_websocket_disconnects_restore_live_session_bridge() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let state = WsServerState::new(fixture.handle.clone());
    let session_id = fixture
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            std::path::PathBuf::from("/tmp"),
        ))
        .await
        .expect("create session")
        .session_id
        .to_string();
    state.session_owners.lock().await.insert(
        session_id.clone(),
        HashSet::from([
            "conn-a".to_string(),
            "conn-b".to_string(),
            "conn-c".to_string(),
        ]),
    );
    for conn_id in ["conn-a", "conn-b", "conn-c"] {
        let (bridge_tx, mut bridge_rx) = mpsc::channel(4);
        let bridge = ClientBridgeSender::for_connection(bridge_tx, conn_id);
        state
            .connection_bridges
            .lock()
            .await
            .insert(conn_id.to_string(), bridge.clone());
        if conn_id == "conn-c" {
            fixture
                .handle
                .set_session_bridge(&session_id, bridge)
                .await
                .expect("set initial session bridge");
        }
        tokio::spawn(async move { while bridge_rx.recv().await.is_some() {} });
    }
    fixture
        .handle
        .set_session_bridge(
            &session_id,
            state.connection_bridges.lock().await["conn-a"].clone(),
        )
        .await
        .expect("make conn-a active");

    let ((), ()) = tokio::join!(
        reconcile_websocket_disconnect(&state, "conn-a"),
        reconcile_websocket_disconnect(&state, "conn-b"),
    );

    assert_eq!(
        state.session_owners.lock().await.get(&session_id).cloned(),
        Some(HashSet::from(["conn-c".to_string()]))
    );
    let route = fixture
        .config
        .session_bridges
        .lock()
        .expect("bridge routes lock")
        .get(&session_id)
        .cloned()
        .expect("live subscriber should own the session bridge");
    assert_eq!(route.bridge.connection_id(), Some("conn-c"));
}

#[tokio::test]
async fn disconnected_websocket_cannot_be_reattached_by_in_flight_dispatch() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let state = WsServerState::new(fixture.handle.clone());
    let conn_id = "conn-race";
    let (bridge_tx, _bridge_rx) = mpsc::channel(4);
    let bridge = ClientBridgeSender::for_connection(bridge_tx, conn_id);
    let connection_state = bridge.connection_state().expect("connection state");
    state
        .connection_bridges
        .lock()
        .await
        .insert(conn_id.to_string(), bridge.clone());

    let attachment_guard = connection_state.lock_attachment().await;
    let disconnect_state = state.clone();
    let disconnect = tokio::spawn(async move {
        reconcile_websocket_disconnect(&disconnect_state, conn_id).await;
    });
    timeout(Duration::from_secs(2), async {
        loop {
            if !state.connection_bridges.lock().await.contains_key(conn_id) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("disconnect should remove the connection bridge");

    let (wire_tx, mut wire_rx) = mpsc::channel(4);
    let dispatch = tokio::spawn(crate::acp::shared::dispatch_rpc_message_with_context(
        crate::acp::shared::RpcDispatchState {
            agent: fixture.handle.clone(),
            session_owners: state.session_owners.clone(),
            pending_elicitations: state.pending_elicitations.clone(),
            conn_id: conn_id.to_string(),
            tx: wire_tx,
        },
        crate::acp::shared::RpcMessage {
            jsonrpc: "2.0".to_string(),
            method: crate::acp::protocol::AGENT_METHOD_NAMES
                .session_new
                .to_string(),
            params: serde_json::json!({"cwd": "/tmp", "mcpServers": []}),
            id: Some(serde_json::json!(1)),
        },
        crate::acp::shared::RpcDispatchContext {
            session_hooks: None,
            session_bridge: Some(bridge),
            elicitation_recovery: None,
            translator: None,
            session_load: None,
            delivery: None,
        },
    ));
    tokio::task::yield_now().await;
    drop(attachment_guard);

    dispatch.await.expect("dispatch should finish");
    disconnect.await.expect("disconnect should finish");
    let response = timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("lifecycle response should arrive")
        .expect("wire channel should remain open");
    let response: serde_json::Value = serde_json::from_str(&response).expect("JSON response");
    let session_id = response["result"]["sessionId"]
        .as_str()
        .expect("session id in lifecycle response");

    assert!(
        state
            .session_owners
            .lock()
            .await
            .get(session_id)
            .is_none_or(|owners| !owners.contains(conn_id)),
        "disconnected connection must not regain session ownership"
    );
    assert!(
        fixture
            .config
            .session_bridges
            .lock()
            .expect("bridge routes lock")
            .get(session_id)
            .is_none_or(|route| route.bridge.connection_id() != Some(conn_id)),
        "disconnected connection must not retain a session bridge"
    );
    assert!(!connection_state.is_active());
}

#[tokio::test]
async fn websocket_response_router_handles_errors_unknown_ids_and_disconnects() {
    let pending: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let (error_tx, error_rx) = oneshot::channel();
    pending.lock().await.insert(
        "\"request-1\"".to_string(),
        PendingWsRequest {
            method: "test/error",
            response_tx: error_tx,
            write: None,
        },
    );

    assert!(
        route_websocket_response(
            &pending,
            serde_json::json!("request-1"),
            None,
            Some(serde_json::json!({"code": -32603, "message": "failed"})),
        )
        .await
    );
    assert_eq!(
        error_rx.await.expect("response receiver"),
        Err(serde_json::json!({"code": -32603, "message": "failed"}))
    );
    assert!(!route_websocket_response(&pending, serde_json::json!("unknown"), None, None).await);

    let (disconnect_tx, disconnect_rx) = oneshot::channel();
    pending.lock().await.insert(
        "\"request-2\"".to_string(),
        PendingWsRequest {
            method: "test/disconnect",
            response_tx: disconnect_tx,
            write: None,
        },
    );
    cancel_pending_websocket_requests(&pending).await;
    assert!(disconnect_rx.await.expect("disconnect response").is_err());
    assert!(pending.lock().await.is_empty());
}

#[tokio::test]
async fn websocket_event_forwarder_deduplicates_elicitation_requests() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let state = WsServerState::new(fixture.handle.clone());
    state.session_owners.lock().await.insert(
        "ws-session".to_string(),
        HashSet::from(["conn".to_string()]),
    );
    let (waiter_tx, _waiter_rx) = oneshot::channel();
    insert_pending_elicitation(
        &fixture.handle.pending_elicitations(),
        "duplicate".to_string(),
        "ws-session".to_string(),
        waiter_tx,
    )
    .await;
    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(4);
    let cancel = CancellationToken::new();
    spawn_event_forwarders(
        state,
        ConnectionEventState {
            conn_id: "conn".to_string(),
            tx: wire_tx.into(),
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: cancel.clone(),
            delivery: crate::acp::delivery::ConnectionDelivery::new(None, cancel.clone()),
        },
        test_translator(),
    );

    let event = elicitation_event("ws-session", "duplicate");
    fixture.config.event_sink.fanout().publish(event.clone());
    fixture.config.event_sink.fanout().publish(event);

    let first = timeout(Duration::from_secs(2), wire_rx.recv())
        .await
        .expect("first request should arrive")
        .expect("wire channel should remain open");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&first).unwrap()["method"],
        "elicitation/create"
    );
    assert!(
        timeout(Duration::from_millis(100), wire_rx.recv())
            .await
            .is_err()
    );
    cancel.cancel();
}

// ── Permission interactions over WebSocket ───────────────────────────────────

fn permission_request_for_test(session_id: &str, tool_call_id: &str) -> RequestPermissionRequest {
    RequestPermissionRequest::new(
        session_id.to_string(),
        ToolCallUpdate::new(
            ToolCallId::from(tool_call_id.to_string()),
            ToolCallUpdateFields::new().title("Run shell"),
        ),
        vec![
            PermissionOption::new(
                PermissionOptionId::from("allow_once"),
                "Allow once",
                PermissionOptionKind::AllowOnce,
            ),
            PermissionOption::new(
                PermissionOptionId::from("reject"),
                "Reject once",
                PermissionOptionKind::RejectOnce,
            ),
        ],
    )
}

async fn register_permission_for_test(
    fixture: &crate::test_utils::TestAgent,
    session_id: &str,
    permission_id: &str,
) -> oneshot::Receiver<crate::elicitation::ElicitationResponse> {
    let (tx, rx) = oneshot::channel();
    crate::elicitation::register_pending_permission(
        &fixture.handle.pending_elicitations(),
        permission_id.to_string(),
        session_id.to_string(),
        permission_request_for_test(session_id, permission_id),
        Some("run".to_string()),
        Some(permission_id.to_string()),
        tx,
    )
    .await;
    rx
}

async fn deliver_permission_for_test(
    fixture: &crate::test_utils::TestAgent,
    conn_id: &str,
    session_id: &str,
    permission_id: &str,
) -> (
    PendingWsRequestMap,
    mpsc::Receiver<String>,
    CancellationToken,
) {
    let claim = crate::elicitation::claim_live_elicitation_delivery(
        fixture.handle.as_ref(),
        session_id,
        permission_id,
        conn_id,
    )
    .await
    .expect("permission interaction is claimable");
    let pending: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let (wire_tx, wire_rx) = mpsc::channel::<String>(16);
    let connection = connection_state_for_test(
        conn_id,
        wire_tx,
        pending.clone(),
        Arc::new(AtomicU64::new(1)),
    );
    let cancel = connection.connection_cancel.clone();
    super::websocket::deliver_claimed_websocket_permission(
        fixture.handle.clone(),
        claim,
        connection,
    )
    .await
    .expect("permission request is written to the wire");
    (pending, wire_rx, cancel)
}

fn selected(option_id: &str) -> serde_json::Value {
    serde_json::json!({"outcome": {"outcome": "selected", "optionId": option_id}})
}

#[tokio::test]
async fn permission_is_delivered_as_request_permission_and_selected_option_resolves() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let waiter = register_permission_for_test(&fixture, "session", "call-1").await;
    let (pending, mut wire, _cancel) =
        deliver_permission_for_test(&fixture, "conn", "session", "call-1").await;

    let request: serde_json::Value = serde_json::from_str(&wire.recv().await.unwrap()).unwrap();
    assert_eq!(request["method"], "session/request_permission");
    assert_eq!(request["params"]["toolCall"]["toolCallId"], "call-1");

    assert!(
        route_websocket_response(
            &pending,
            request["id"].clone(),
            Some(selected("allow_once")),
            None
        )
        .await
    );
    let answer = timeout(Duration::from_secs(2), waiter)
        .await
        .expect("answer reaches the waiting tool")
        .unwrap();
    assert_eq!(answer.selected_permission_option(), Some("allow_once"));
    assert!(
        !fixture
            .handle
            .pending_elicitations()
            .lock()
            .await
            .contains_key("call-1")
    );
}

#[tokio::test]
async fn permission_event_issues_authority_then_request_on_secure_connection_without_form_support()
{
    let fixture = crate::test_utils::TestAgent::new().await;
    let state = WsServerState::new(fixture.handle.clone());
    let session_id = "perm-authority-session";
    state
        .session_owners
        .lock()
        .await
        .insert(session_id.to_string(), HashSet::from(["conn".to_string()]));
    // Secure connection that did NOT advertise form-elicitation support.
    state
        .elicitation_recovery
        .register_connection("conn".to_string(), true)
        .await;
    let _waiter = register_permission_for_test(&fixture, session_id, "perm-a").await;

    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(8);
    let cancel = CancellationToken::new();
    spawn_event_forwarders(
        state,
        ConnectionEventState {
            conn_id: "conn".to_string(),
            tx: wire_tx.into(),
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: cancel.clone(),
            delivery: crate::acp::delivery::ConnectionDelivery::new(None, cancel.clone()),
        },
        test_translator(),
    );
    fixture
        .config
        .event_sink
        .fanout()
        .publish(EventEnvelope::Ephemeral(EphemeralEvent {
            session_seq: 0,
            session_id: session_id.to_string(),
            timestamp: 1,
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::PermissionRequested {
                permission_id: "perm-a".to_string(),
                task_id: None,
                tool_name: "shell".to_string(),
                reason: "needs permission".to_string(),
                tool_call_id: "perm-a".to_string(),
                request: Some(permission_request_for_test(session_id, "perm-a")),
            },
        }));

    let authority: serde_json::Value = serde_json::from_str(
        &timeout(Duration::from_secs(2), wire_rx.recv())
            .await
            .expect("authority notification is sent for a permission request")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        authority["method"],
        crate::control::elicitation_recovery::ELICITATION_RECOVERY_AUTHORITY_NOTIFICATION
    );
    assert_eq!(authority["params"]["session_id"], session_id);
    assert_eq!(
        authority["params"]["resume_authority"]
            .as_str()
            .map(str::len),
        Some(64)
    );

    let request: serde_json::Value = serde_json::from_str(
        &timeout(Duration::from_secs(2), wire_rx.recv())
            .await
            .expect("the permission request follows the authority")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(request["method"], "session/request_permission");
    cancel.cancel();
}

#[tokio::test]
async fn recovery_attach_delivers_claimed_permission_as_request_permission() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let state = WsServerState::new(fixture.handle.clone());
    let waiter = register_permission_for_test(&fixture, "session", "perm-1").await;

    for conn in ["original", "replacement"] {
        state
            .elicitation_recovery
            .register_connection(conn.to_string(), true)
            .await;
        state
            .elicitation_recovery
            .record_client_capabilities(conn, true)
            .await;
    }
    let secret = state
        .elicitation_recovery
        .issue_for_session("original", "session", state.agent.as_ref())
        .await
        .expect("a pending permission is covered by the issued authority");

    let attached = state
        .elicitation_recovery
        .authorize_attach(
            "replacement",
            &crate::control::elicitation_recovery::AttachPendingElicitationSessionRequest {
                version: crate::control::elicitation_recovery::ELICITATION_RECOVERY_VERSION,
                session_id: "session".to_string(),
                resume_authority: secret,
            },
            state.agent.as_ref(),
        )
        .await
        .expect("attach succeeds");
    assert_eq!(attached.elicitation_ids, vec!["perm-1".to_string()]);

    let pending: PendingWsRequestMap = Arc::new(Mutex::new(HashMap::new()));
    let (wire_tx, mut wire) = mpsc::channel::<String>(16);
    let connection = connection_state_for_test(
        "replacement",
        wire_tx,
        pending.clone(),
        Arc::new(AtomicU64::new(1)),
    );
    super::websocket::deliver_attached_interactions(
        &state.agent,
        &state.elicitation_recovery,
        "session",
        &connection,
    )
    .await;

    let request: serde_json::Value = serde_json::from_str(
        &timeout(Duration::from_secs(2), wire.recv())
            .await
            .expect("the claimed permission reaches the attaching connection")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(request["method"], "session/request_permission");
    assert_eq!(request["params"]["toolCall"]["toolCallId"], "perm-1");
    assert!(
        route_websocket_response(
            &pending,
            request["id"].clone(),
            Some(selected("allow_once")),
            None
        )
        .await
    );
    let answer = timeout(Duration::from_secs(2), waiter)
        .await
        .expect("answer reaches the waiting tool")
        .unwrap();
    assert_eq!(answer.selected_permission_option(), Some("allow_once"));
}

#[tokio::test]
async fn permission_disconnect_keeps_request_pending_and_next_client_decides() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let mut waiter = register_permission_for_test(&fixture, "session", "call-d").await;
    let (_pending, mut wire, cancel) =
        deliver_permission_for_test(&fixture, "old", "session", "call-d").await;
    let _ = wire.recv().await.unwrap();

    // The first connection closes without answering: not a decision.
    cancel.cancel();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(matches!(
        waiter.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    assert!(
        fixture
            .handle
            .pending_elicitations()
            .lock()
            .await
            .contains_key("call-d")
    );

    // A later client attaching is offered the same request again.
    assert_eq!(
        crate::elicitation::undelivered_permission_ids_for_session(
            fixture.handle.as_ref(),
            "session",
            "new"
        )
        .await,
        vec!["call-d".to_string()]
    );
    let (pending, mut new_wire, _cancel) =
        deliver_permission_for_test(&fixture, "new", "session", "call-d").await;
    let request: serde_json::Value = serde_json::from_str(&new_wire.recv().await.unwrap()).unwrap();
    assert_eq!(request["method"], "session/request_permission");
    assert!(
        route_websocket_response(
            &pending,
            request["id"].clone(),
            Some(selected("reject")),
            None
        )
        .await
    );
    let answer = timeout(Duration::from_secs(2), waiter)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answer.selected_permission_option(), Some("reject"));
}

#[tokio::test]
async fn permission_malformed_answer_stays_pending_and_is_redelivered() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let mut waiter = register_permission_for_test(&fixture, "session", "call-m").await;
    let (pending, mut wire, _cancel) =
        deliver_permission_for_test(&fixture, "conn", "session", "call-m").await;
    let first: serde_json::Value = serde_json::from_str(&wire.recv().await.unwrap()).unwrap();

    // Unknown option, then an unparseable payload: neither grants nor rejects.
    assert!(
        route_websocket_response(
            &pending,
            first["id"].clone(),
            Some(selected("not-an-option")),
            None
        )
        .await
    );
    let second: serde_json::Value = serde_json::from_str(
        &timeout(Duration::from_secs(2), wire.recv())
            .await
            .expect("request is re-delivered")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(second["method"], "session/request_permission");
    assert_ne!(second["id"], first["id"]);
    assert!(
        route_websocket_response(
            &pending,
            second["id"].clone(),
            Some(serde_json::json!({"nonsense": true})),
            None
        )
        .await
    );
    let third: serde_json::Value = serde_json::from_str(
        &timeout(Duration::from_secs(2), wire.recv())
            .await
            .expect("request is re-delivered again")
            .unwrap(),
    )
    .unwrap();
    assert!(matches!(
        waiter.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    assert!(
        fixture
            .handle
            .pending_elicitations()
            .lock()
            .await
            .contains_key("call-m")
    );

    // A dismissed (cancelled) outcome is not a decision either.
    assert!(
        route_websocket_response(
            &pending,
            third["id"].clone(),
            Some(serde_json::json!({"outcome": {"outcome": "cancelled"}})),
            None
        )
        .await
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(matches!(
        waiter.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    assert!(
        fixture
            .handle
            .pending_elicitations()
            .lock()
            .await
            .contains_key("call-m")
    );
}

#[tokio::test]
async fn permission_two_connections_first_valid_answer_wins_second_is_stale() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let waiter = register_permission_for_test(&fixture, "session", "call-w").await;
    let (pending_a, mut wire_a, _cancel_a) =
        deliver_permission_for_test(&fixture, "a", "session", "call-w").await;
    let (pending_b, mut wire_b, _cancel_b) =
        deliver_permission_for_test(&fixture, "b", "session", "call-w").await;
    let request_a: serde_json::Value = serde_json::from_str(&wire_a.recv().await.unwrap()).unwrap();
    let request_b: serde_json::Value = serde_json::from_str(&wire_b.recv().await.unwrap()).unwrap();

    // `b` claimed last, so `a`'s delivery is superseded and cannot decide.
    assert!(
        route_websocket_response(
            &pending_a,
            request_a["id"].clone(),
            Some(selected("allow_once")),
            None
        )
        .await
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        fixture
            .handle
            .pending_elicitations()
            .lock()
            .await
            .contains_key("call-w"),
        "a superseded delivery must not decide the call"
    );

    assert!(
        route_websocket_response(
            &pending_b,
            request_b["id"].clone(),
            Some(selected("reject")),
            None
        )
        .await
    );
    let answer = timeout(Duration::from_secs(2), waiter)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answer.selected_permission_option(), Some("reject"));

    // Resolved once: any later answer is rejected as not pending.
    let late = crate::elicitation::resolve_claimed_elicitation(
        fixture.handle.as_ref(),
        "session",
        "call-w",
        "b",
        2,
        crate::elicitation::ElicitationResponse::permission_selected("allow_once"),
    )
    .await
    .unwrap();
    assert_eq!(late, crate::elicitation::ElicitationResolution::NotFound);
}

/// Prompt `session/update` notifications reach the wire before the prompt
/// response. Sessions hold no client bridge, so this ordering comes from the
/// event forwarder alone.
#[tokio::test]
async fn local_prompt_updates_are_sent_before_prompt_response() {
    use crate::test_utils::{MockChatResponse, MockLlmProvider, SharedLlmProvider, TestAgent};

    let mut mock = MockLlmProvider::new();
    mock.expect_chat_with_tools()
        .returning(|_, _| Ok(MockChatResponse::text_only("ordered reply").into()));
    mock.expect_chat()
        .returning(|_| Ok(MockChatResponse::text_only("ordered reply").into()));
    let fixture = TestAgent::with_mock_provider(SharedLlmProvider::new(mock, vec![])).await;
    let session_id = crate::send_agent::SendAgent::new_session(
        fixture.handle.as_ref(),
        crate::acp::protocol::NewSessionRequest::new(std::env::temp_dir()),
    )
    .await
    .expect("new session")
    .session_id
    .to_string();

    assert_prompt_updates_precede_response(fixture.handle.clone(), &session_id).await;
}

/// Build a fixture agent whose mock provider answers every prompt, plus one session.
async fn prompt_fixture() -> (crate::test_utils::TestAgent, String) {
    use crate::test_utils::{MockChatResponse, MockLlmProvider, SharedLlmProvider, TestAgent};

    let mut mock = MockLlmProvider::new();
    mock.expect_chat_with_tools()
        .returning(|_, _| Ok(MockChatResponse::text_only("held reply").into()));
    mock.expect_chat()
        .returning(|_| Ok(MockChatResponse::text_only("held reply").into()));
    let fixture = TestAgent::with_mock_provider(SharedLlmProvider::new(mock, vec![])).await;
    let session_id = crate::send_agent::SendAgent::new_session(
        fixture.handle.as_ref(),
        crate::acp::protocol::NewSessionRequest::new(std::env::temp_dir()),
    )
    .await
    .expect("new session")
    .session_id
    .to_string();
    (fixture, session_id)
}

/// The prompt reply of a local session carries the run's `event_tip`, and the
/// tip is a real position of the session's stream.
#[tokio::test]
async fn local_prompt_reply_carries_event_tip() {
    let (fixture, session_id) = prompt_fixture().await;
    let mut response = crate::send_agent::SendAgent::prompt(
        fixture.handle.as_ref(),
        crate::acp::protocol::PromptRequest::new(
            session_id.clone(),
            vec![crate::acp::protocol::ContentBlock::from("hello")],
        ),
    )
    .await
    .expect("prompt");
    let tip = crate::acp::delivery::take_event_tip(&mut response)
        .expect("local prompt reply carries event_tip");
    assert!(tip > 0);
    assert!(tip <= fixture.config.event_sink.session_stream(&session_id).tip());
}

/// Drive a `session/prompt` through the dispatcher on a connection whose
/// forwarders are not attached, so its delivery position never reaches the
/// tip. Returns the wire receiver and the dispatch task.
async fn dispatch_prompt_without_forwarders(
    fixture: &crate::test_utils::TestAgent,
    session_id: &str,
    delivery: Arc<crate::acp::delivery::ConnectionDelivery>,
) -> (mpsc::Receiver<String>, tokio::task::JoinHandle<()>) {
    let state = WsServerState::new(fixture.handle.clone());
    let (wire_tx, wire_rx) = mpsc::channel::<String>(256);
    let agent = fixture.handle.clone();
    let session_id = session_id.to_string();
    let task = tokio::spawn(async move {
        super::shared::dispatch_rpc_message_with_context(
            super::shared::RpcDispatchState {
                agent,
                session_owners: state.session_owners.clone(),
                pending_elicitations: state.pending_elicitations.clone(),
                conn_id: "conn".to_string(),
                tx: wire_tx,
            },
            super::shared::RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: "session/prompt".to_string(),
                params: serde_json::json!({
                    "sessionId": session_id,
                    "prompt": [{"type": "text", "text": "hello"}]
                }),
                id: Some(serde_json::json!(7)),
            },
            super::shared::RpcDispatchContext {
                delivery: Some(delivery),
                ..Default::default()
            },
        )
        .await;
    });
    (wire_rx, task)
}

/// The response is withheld while the connection has not delivered the
/// prompt's updates, and is released (not lost) when the connection closes.
#[tokio::test]
async fn prompt_response_waits_for_updates_and_is_released_on_connection_close() {
    let (fixture, session_id) = prompt_fixture().await;
    let cancel = CancellationToken::new();
    let delivery = crate::acp::delivery::ConnectionDelivery::new(None, cancel.clone());
    let (mut wire_rx, task) =
        dispatch_prompt_without_forwarders(&fixture, &session_id, delivery).await;

    assert!(
        timeout(Duration::from_millis(400), wire_rx.recv())
            .await
            .is_err(),
        "response must be held while the updates are undelivered"
    );

    cancel.cancel();
    let raw = timeout(Duration::from_secs(5), wire_rx.recv())
        .await
        .expect("response released on close")
        .expect("wire open");
    let message: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(message["id"], serde_json::json!(7));
    assert!(message.get("error").is_none() || message["error"].is_null());
    assert!(
        message["result"]["_meta"]["querymt"]
            .get("eventTip")
            .is_none(),
        "the internal event tip never reaches the client: {message}"
    );
    assert!(
        message["result"]["_meta"]["querymt"]
            .get("runOutcome")
            .is_none(),
        "nor does the run outcome: {message}"
    );
    assert!(
        message["result"]["_meta"]["querymt"]["messageId"].is_string(),
        "the response names the inserted message: {message}"
    );
    task.await.unwrap();
}

/// A slow second connection does not delay the requesting connection: each
/// connection waits on its own delivery position only.
#[tokio::test]
async fn slow_second_connection_does_not_delay_the_prompt_response() {
    let (fixture, session_id) = prompt_fixture().await;

    // Connection B observes the session but never handles its events.
    let slow_cancel = CancellationToken::new();
    let slow = crate::acp::delivery::ConnectionDelivery::new(None, slow_cancel.clone());
    let slow_state = WsServerState::new(fixture.handle.clone());
    let (slow_wire_tx, _slow_wire_rx) = mpsc::channel::<String>(1);
    let mut slow_events = fixture.config.event_sink.fanout().subscribe();
    let slow_holder = tokio::spawn({
        let slow = slow.clone();
        async move {
            let mut held = Vec::new();
            while let Ok(event) = slow_events.recv().await {
                // Admit but never finish: guards stay alive.
                held.extend(slow.admit(event).await);
            }
        }
    });
    drop((slow_state, slow_wire_tx));

    // Connection A is fully served.
    assert_prompt_updates_precede_response(fixture.handle.clone(), &session_id).await;

    slow_holder.abort();
    slow_cancel.cancel();
}

/// Drive `session/prompt` through the real dispatcher with the connection's
/// event forwarders attached, and assert every assistant update precedes the
/// response on the wire.
pub(crate) async fn assert_prompt_updates_precede_response(
    agent: Arc<crate::agent::AgentRuntime>,
    session_id: &str,
) {
    assert_prompt_text_updates_precede_response(agent, session_id, "hello").await;
}

/// Same as [`assert_prompt_updates_precede_response`] for an arbitrary prompt
/// text (for example a native `/worktree` command).
pub(crate) async fn assert_prompt_text_updates_precede_response(
    agent: Arc<crate::agent::AgentRuntime>,
    session_id: &str,
    text: &str,
) {
    let state = WsServerState::new(agent.clone());
    let (wire_tx, mut wire_rx) = mpsc::channel::<String>(256);
    let cancel = CancellationToken::new();
    let delivery = crate::acp::delivery::ConnectionDelivery::new(
        Some(agent.config.event_sink.journal().clone()),
        cancel.clone(),
    );
    spawn_event_forwarders(
        state.clone(),
        ConnectionEventState {
            conn_id: "conn".to_string(),
            tx: wire_tx.clone().into(),
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: cancel.clone(),
            delivery: delivery.clone(),
        },
        test_translator(),
    );

    // Dispatch with the connection's delivery context, exactly as the
    // WebSocket transport does, so the response waits for the prompt's updates.
    super::shared::dispatch_rpc_message_with_context(
        super::shared::RpcDispatchState {
            agent,
            session_owners: state.session_owners.clone(),
            pending_elicitations: state.pending_elicitations.clone(),
            conn_id: "conn".to_string(),
            tx: wire_tx,
        },
        super::shared::RpcMessage {
            jsonrpc: "2.0".to_string(),
            method: "session/prompt".to_string(),
            params: serde_json::json!({
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": text}]
            }),
            id: Some(serde_json::json!(42)),
        },
        super::shared::RpcDispatchContext {
            delivery: Some(delivery),
            ..Default::default()
        },
    )
    .await;

    let mut saw_update = false;
    loop {
        let raw = timeout(Duration::from_secs(5), wire_rx.recv())
            .await
            .expect("prompt response arrives")
            .expect("wire open");
        let message: serde_json::Value = serde_json::from_str(&raw).unwrap();
        if message["id"] == serde_json::json!(42) {
            assert!(
                message.get("error").is_none() || message["error"].is_null(),
                "prompt failed: {message}"
            );
            break;
        }
        if message["method"] == "session/update"
            && message["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
        {
            saw_update = true;
        }
    }
    cancel.cancel();
    assert!(
        saw_update,
        "assistant update must be on the wire before the prompt response"
    );
}

/// Attach a connection (forwarders plus delivery) that owns `session_id`.
pub(crate) async fn attach_test_connection(
    state: &WsServerState,
    conn_id: &str,
    session_id: &str,
) -> (
    mpsc::Sender<String>,
    mpsc::Receiver<String>,
    Arc<crate::acp::delivery::ConnectionDelivery>,
    CancellationToken,
) {
    let (wire_tx, wire_rx) = mpsc::channel::<String>(256);
    let cancel = CancellationToken::new();
    let delivery = crate::acp::delivery::ConnectionDelivery::new(
        Some(state.agent.config.event_sink.journal().clone()),
        cancel.clone(),
    );
    state
        .session_owners
        .lock()
        .await
        .entry(session_id.to_string())
        .or_default()
        .insert(conn_id.to_string());
    spawn_event_forwarders(
        state.clone(),
        ConnectionEventState {
            conn_id: conn_id.to_string(),
            tx: wire_tx.clone().into(),
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            forwarded_elicitations: Arc::new(Mutex::new(HashSet::new())),
            request_counter: Arc::new(AtomicU64::new(1)),
            connection_cancel: cancel.clone(),
            delivery: delivery.clone(),
        },
        test_translator(),
    );
    (wire_tx, wire_rx, delivery, cancel)
}

#[tokio::test]
#[expect(
    clippy::excessive_nesting,
    reason = "baseline debt; split, do not copy"
)]
async fn an_unloaded_local_session_can_be_renamed_and_reset() {
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    use tokio_util::task::AbortOnDropHandle;

    let fixture = crate::test_utils::TestAgent::new().await;
    let id = fixture.create_session().await;
    let store = fixture.config.provider.history_store();
    let session = store.get_session(&id).await.unwrap().unwrap();
    let intent = store
        .create_and_set_current_intent_snapshot(
            &id,
            crate::session::domain::IntentSnapshot {
                id: 0,
                session_id: session.id,
                task_id: None,
                summary: "Original intent".into(),
                constraints: None,
                next_step_hint: None,
                revision: 1,
                source: "user_prompt".into(),
                source_ref: None,
                created_at: time::OffsetDateTime::now_utc(),
            },
        )
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let app = router(fixture.handle.clone());
    let _server = AbortOnDropHandle::new(tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    }));
    let (mut socket, _) = timeout(Duration::from_secs(5), connect_async(&url))
        .await
        .unwrap()
        .unwrap();
    for (input, expected) in [
        (json!("  A manual title  "), "A manual title"),
        (json!(null), "Original intent"),
    ] {
        socket
            .send(Message::Text(
                json!({
                    "jsonrpc": "2.0", "id": 1, "method": "_querymt/session/setTitle",
                    "params": {"sessionId": id, "title": input},
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
        let response = timeout(Duration::from_secs(5), async {
            loop {
                if let Message::Text(text) = socket.next().await.unwrap().unwrap() {
                    let message: Value = serde_json::from_str(&text).unwrap();
                    if message["id"] == 1 {
                        break message;
                    }
                }
            }
        })
        .await
        .unwrap();
        let row = store.get_session(&id).await.unwrap().unwrap();
        let updated_at = row
            .updated_at
            .unwrap()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        assert_eq!(
            response["result"],
            json!({"title": expected, "updatedAt": updated_at}),
            "{response}"
        );
        assert_eq!(row.name.as_deref(), input.as_str().map(str::trim));
    }
    let after = store
        .get_initial_intent_snapshot(&id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.id, intent.id);
    assert_eq!(after.summary, intent.summary);
    assert!(store.get_history(&id).await.unwrap().is_empty());
    assert!(fixture.handle.registry.lock().await.get(&id).is_none());
}

#[tokio::test]
async fn remote_bookmarks_and_location_conflicts_cannot_be_renamed() {
    use crate::session::store::RemoteSessionBookmark;
    use serde_json::json;

    let fixture = crate::test_utils::TestAgent::new().await;
    let local_id = fixture.create_session().await;
    let store = fixture.config.provider.history_store();
    let before = store.get_session_title(&local_id).await.unwrap().unwrap();
    let mut events = fixture.handle.subscribe_events();
    let (connection, mut rx) =
        super::websocket::EmbeddedAcpConnection::open(fixture.handle.clone(), None).await;
    for (id, code) in [
        ("remote-only", "title_remote_session"),
        (&local_id, "title_location_conflict"),
    ] {
        let bookmark = RemoteSessionBookmark {
            session_id: id.into(),
            node_id: "owner".into(),
            peer_label: "Owner".into(),
            cwd: None,
            created_at: 1,
            title: Some("Owner title".into()),
            fork_origin: None,
        };
        store.save_remote_session_bookmark(&bookmark).await.unwrap();
        for title in [json!("Wrong owner"), json!(null)] {
            connection.receive_json(&json!({"jsonrpc": "2.0", "id": "rename", "method": "_querymt/session/setTitle",
                "params": {"sessionId": id, "title": title}}).to_string()).await.unwrap();
            let response = embedded_messages_until(&mut rx, |message| message["id"] == "rename")
                .await
                .pop()
                .unwrap();
            assert_eq!(response["error"]["data"]["code"], code, "{response}");
        }
        assert_eq!(
            store
                .get_remote_session_bookmark(id)
                .await
                .unwrap()
                .unwrap()
                .title,
            bookmark.title
        );
    }
    let after = store.get_session_title(&local_id).await.unwrap().unwrap();
    assert_eq!(before.title, after.title);
    assert_eq!(before.updated_at, after.updated_at);
    assert!(events.try_recv().is_err());
}

async fn embedded_messages_until(
    rx: &mut mpsc::Receiver<String>,
    mut matches: impl FnMut(&serde_json::Value) -> bool,
) -> Vec<serde_json::Value> {
    timeout(Duration::from_secs(5), async {
        let mut messages = Vec::new();
        loop {
            let raw = rx.recv().await.expect("embedded output remains open");
            let message = serde_json::from_str(&raw).expect("valid embedded JSON");
            let done = matches(&message);
            messages.push(message);
            if done {
                return messages;
            }
        }
    })
    .await
    .expect("expected embedded message arrives")
}

#[tokio::test]
async fn saturated_consumer_releases_capacity_on_embedded_json() {
    use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;
    use serde_json::json;

    let rig = Rig::new(&[]).await;
    let (connection, mut rx) =
        super::websocket::EmbeddedAcpConnection::open(rig.handle.clone(), None).await;
    connection
        .send_json(json!({"data": 1}).to_string())
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while rx.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("first data frame occupies the embedding mailbox");
    connection
        .send_json(json!({"data": 2}).to_string())
        .await
        .unwrap();
    connection
        .receive_json(
            &json!({"jsonrpc": "2.0", "id": 9,
        "method": "mcp/message", "params": {}})
            .to_string(),
        )
        .await
        .unwrap();

    let frames = embedded_messages_until(&mut rx, |m| m["id"] == 9).await;
    assert_eq!(
        frames.len(),
        2,
        "control must precede queued data: {frames:?}"
    );
    assert_eq!(frames[0]["data"], 1);
    assert_eq!(frames[1]["error"]["code"], -32600);
    assert_eq!(
        embedded_messages_until(&mut rx, |_| true).await[0]["data"],
        2
    );
}

// Both JSON edges run the same scripted provider against the actual dispatcher.
#[tokio::test]
async fn duplex_transports_agree_on_native_json() {
    run_native_json_wire(false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn existing_mcp_clients_coexist_on_native_json() {
    run_native_json_wire(true).await;
}

#[tokio::test]
async fn reject_unavailable_targets() {
    use crate::session::store::RemoteSessionBookmark;
    use serde_json::json;

    let fixture = crate::test_utils::TestAgent::new()
        .await
        .with_extensions(vec![crate::acp::extension::factory()]);
    let cold = fixture.create_session().await;
    fixture.handle.stop_session(&cold).await.unwrap();
    let store = fixture.config.provider.history_store();
    assert!(store.get_session(&cold).await.unwrap().is_some());
    let remote = "remote-bookmark";
    store
        .save_remote_session_bookmark(&RemoteSessionBookmark {
            session_id: remote.into(),
            node_id: "peer".into(),
            peer_label: "Peer".into(),
            cwd: None,
            created_at: 1,
            title: Some("Private title".into()),
            fork_origin: None,
        })
        .await
        .unwrap();
    let (connection, mut rx) =
        super::websocket::EmbeddedAcpConnection::open(fixture.handle.clone(), None).await;
    let attach = |target: &str| {
        json!({"sessionId": target, "server": {
            "type": "acp", "name": "project", "serverId": "p7"
        }})
    };
    let mut unavailable = None;
    for (id, method, params, code) in [
        (
            1,
            "_querymt/session/attachMcpProvider",
            attach(&cold),
            -32601,
        ),
        (2, "initialize", json!({"protocolVersion": 1}), 0),
        (
            3,
            "_querymt/session/attachMcpProvider",
            attach("not-loaded"),
            -32002,
        ),
        (
            4,
            "_querymt/session/detachMcpProvider",
            json!({"sessionId": "not-loaded", "attachmentId": "00000000-0000-0000-0000-000000000001"}),
            -32002,
        ),
        (
            5,
            "_querymt/session/attachMcpProvider",
            attach(&cold),
            -32002,
        ),
        (
            6,
            "_querymt/session/attachMcpProvider",
            attach(remote),
            -32002,
        ),
    ] {
        connection
            .receive_json(
                &json!({"jsonrpc": "2.0", "id": id,
            "method": method, "params": params})
                .to_string(),
            )
            .await
            .unwrap();
        let frames =
            embedded_messages_until(&mut rx, |m| m["id"] == id || m["method"] == "mcp/message")
                .await;
        let response = frames.last().unwrap();
        assert_eq!(response["id"], id, "{response}");
        if code == 0 {
            assert!(response["result"].is_object());
        } else {
            let error = &response["error"];
            assert_eq!(error["code"], code, "{response}");
            if code == -32002 {
                assert!(error.get("data").is_none(), "{response}");
                assert_eq!(unavailable.get_or_insert_with(|| error.clone()), error);
            }
            let serialized = response.to_string();
            for private in ["not-loaded", cold.as_str(), remote, "Private title"] {
                assert!(!serialized.contains(private), "{response}");
            }
        }
    }
    let registry = fixture.handle.registry.lock().await;
    assert!(registry.get(&cold).is_none());
    assert!(registry.get(remote).is_none());
}

#[cfg(feature = "dashboard-server")]
#[tokio::test]
async fn reject_unavailable_targets_at_dashboard_origin_guard() {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let fixture = crate::test_utils::TestAgent::new().await;
    let router = super::websocket::same_origin_router(fixture.handle.clone());
    let request = "ws://localhost/acp/ws".into_client_request().unwrap();
    let (mut parts, ()) = request.into_parts();
    parts
        .headers
        .insert("Origin", "http://other.invalid".parse().unwrap());
    let response = router
        .oneshot(axum::http::Request::from_parts(
            parts,
            axum::body::Body::empty(),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);
}

enum NativeJsonPeer {
    Embedded(
        super::websocket::EmbeddedAcpConnection,
        mpsc::Receiver<String>,
    ),
    WebSocket(
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ),
}

use querymt_agent_kernel::test_utils::mcp_resume_rig::NativeMcpWire;

impl NativeMcpWire for NativeJsonPeer {
    async fn send_frame(&mut self, frame: serde_json::Value) {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message;
        match self {
            Self::Embedded(edge, _) => edge.receive_json(&frame.to_string()).await.unwrap(),
            Self::WebSocket(socket) => socket
                .send(Message::Text(frame.to_string().into()))
                .await
                .unwrap(),
        }
    }

    async fn read_frame(&mut self) -> serde_json::Value {
        use futures_util::StreamExt;
        match self {
            Self::Embedded(_, rx) => serde_json::from_str(&rx.recv().await.unwrap()).unwrap(),
            Self::WebSocket(socket) => {
                serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap()
            }
        }
    }
}

async fn run_native_json_wire(coexist: bool) {
    use querymt_agent_kernel::test_utils::mcp_resume_rig::{Rig, exercise_native_mcp_wire};
    use tokio::net::TcpListener;
    use tokio_tungstenite::connect_async;
    use tokio_util::task::AbortOnDropHandle;

    async fn exercise(peer: NativeJsonPeer, coexist: bool, rig: &Rig) {
        #[cfg(unix)]
        if coexist {
            use querymt_agent_kernel::test_utils::mcp_resume_rig::exercise_existing_mcp_clients_coexist;
            return exercise_existing_mcp_clients_coexist(peer, rig).await;
        }
        assert!(!coexist);
        exercise_native_mcp_wire(peer, rig).await;
    }

    async fn rig() -> Rig {
        Rig::build(&[], |builder| {
            builder.with_denied_tools(["remote.structured".parse().unwrap()])
        })
        .await
    }
    let embedded_rig = rig().await;
    let (embedded, rx) =
        super::websocket::EmbeddedAcpConnection::open(embedded_rig.handle.clone(), None).await;
    exercise(
        NativeJsonPeer::Embedded(embedded, rx),
        coexist,
        &embedded_rig,
    )
    .await;

    let rig = rig().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = router(rig.handle.clone());
    let _server = AbortOnDropHandle::new(tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    }));
    let (socket, _) = timeout(
        Duration::from_secs(5),
        connect_async(format!("ws://{addr}/acp/ws")),
    )
    .await
    .unwrap()
    .unwrap();
    exercise(NativeJsonPeer::WebSocket(socket), coexist, &rig).await;
}

mod independent_provider {
    use super::*;
    use querymt_agent_kernel::test_utils::mcp_resume_rig::{Rig, has};
    use serde_json::{Value, json};
    use tokio_tungstenite::connect_async;
    use tokio_util::task::AbortOnDropHandle;

    const ATTACH: &str = "_querymt/session/attachMcpProvider";
    const DETACH: &str = "_querymt/session/detachMcpProvider";
    const TOOLS_CHANGED: &str = "querymt/session/toolsChanged";

    impl NativeJsonPeer {
        async fn request(&mut self, id: &str, method: &str, params: Value) {
            self.send_frame(
                json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
            )
            .await;
        }

        async fn reply(&mut self, request: &Value, result: Value) {
            self.send_frame(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}))
                .await;
        }

        async fn until(&mut self, matches: impl Fn(&Value) -> bool) -> (Value, Vec<Value>) {
            timeout(Duration::from_secs(8), async {
                let mut before = Vec::new();
                loop {
                    let frame = self.read_frame().await;
                    if matches(&frame) {
                        return (frame, before);
                    }
                    before.push(frame);
                }
            })
            .await
            .expect("expected wire frame")
        }

        async fn result(&mut self, id: &str) -> (Value, Vec<Value>) {
            let (response, before) = self.until(|frame| frame["id"] == id).await;
            assert!(response.get("result").is_some(), "{response}");
            (response["result"].clone(), before)
        }

        async fn list_tool(&mut self, name: &str) {
            let frames = self.list_tool_with_ttl(name, 60_000).await;
            assert_no_session_delivery(&frames);
        }

        async fn list_tool_with_ttl(&mut self, name: &str, ttl_ms: u64) -> Vec<Value> {
            let mut frames = Vec::new();
            for (method, result) in [
                (
                    "server/discover",
                    json!({"supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}}}),
                ),
                (
                    "tools/list",
                    json!({"tools": [{"name": name, "inputSchema": {"type": "object"}}]}),
                ),
            ] {
                let (request, before) = self.until(|m| m["method"] == "mcp/message").await;
                frames.extend(before);
                assert_eq!(request["params"]["method"], method, "{request}");
                assert_unattributed(&request);
                let mut result = result;
                result["ttlMs"] = json!(ttl_ms);
                result["cacheScope"] = json!("private");
                self.reply(&request, json!({"result": result})).await;
            }
            frames
        }

        async fn start_prompt(&mut self, id: &str, session: &Value) {
            self.request(
                id,
                "session/prompt",
                json!({"sessionId": session,
                "prompt": [{"type": "text", "text": "Run the provider tool"}]}),
            )
            .await;
        }

        async fn permission(&mut self, session: &Value, prompt: &str) -> Value {
            let (frame, _) = self
                .until(|m| m["method"] == "session/request_permission" || m["id"] == prompt)
                .await;
            assert_eq!(frame["method"], "session/request_permission", "{frame}");
            assert_eq!(&frame["params"]["sessionId"], session);
            frame
        }

        async fn assert_provider_only(&mut self) {
            self.request("barrier", "_querymt/capabilities", json!({}))
                .await;
            let (_, before) = self.result("barrier").await;
            assert_no_session_delivery(&before);
            assert!(
                before.iter().all(|m| m["method"] != "mcp/message"),
                "{before:?}"
            );
        }
    }

    fn assert_no_session_delivery(frames: &[Value]) {
        for frame in frames {
            let method = frame["method"].as_str().unwrap_or_default();
            assert!(
                !method.starts_with("session/") && method != TOOLS_CHANGED,
                "{frame}"
            );
        }
    }

    fn assert_unattributed(frame: &Value) {
        assert!(frame["params"].get("sessionId").is_none(), "{frame}");
        assert!(frame["params"].get("toolCallId").is_none(), "{frame}");
    }

    fn assert_failed_once(frames: &[Value], tool: &str) {
        let count = frames
            .iter()
            .filter(|frame| {
                let update = &frame["params"]["update"];
                update["toolCallId"] == tool && update["status"] == "failed"
            })
            .count();
        assert_eq!(count, 1, "{frames:?}");
    }

    #[tokio::test]
    async fn ordinary_websocket_accepts_ten_mib_prompt_attachment() {
        large_prompt_attachment(true).await;
    }

    #[tokio::test]
    async fn ordinary_embedded_accepts_ten_mib_prompt_attachment() {
        large_prompt_attachment(false).await;
    }

    async fn ordinary_session(rig: &Rig, peer: &mut NativeJsonPeer) -> Value {
        peer.request("init", "initialize", json!({"protocolVersion": 1}))
            .await;
        peer.result("init").await;
        peer.request(
            "new",
            "session/new",
            json!({"cwd": rig.dir(), "mcpServers": []}),
        )
        .await;
        let session = peer.result("new").await.0["sessionId"].clone();
        assert!(session.is_string());
        session
    }

    async fn large_prompt_attachment(websocket: bool) {
        use base64::Engine as _;
        let rig = Rig::new(&[]).await;
        let (mut peer, _unused, _server) = pair(&rig, websocket).await;
        let session = ordinary_session(&rig, &mut peer).await;
        let data = base64::engine::general_purpose::STANDARD.encode(vec![0; 10 * 1024 * 1024]);
        peer.request(
            "large-prompt",
            "session/prompt",
            json!({"sessionId": session, "prompt": [
                {"type": "text", "text": "Receive an attachment"},
                {"type": "image", "data": data, "mimeType": "image/png"}
            ]}),
        )
        .await;
        assert_eq!(
            peer.result("large-prompt").await.0["stopReason"],
            "end_turn"
        );
    }

    #[tokio::test]
    async fn ordinary_websocket_delivers_large_tool_output_and_later_updates() {
        large_tool_output(true).await;
    }

    #[tokio::test]
    async fn ordinary_embedded_delivers_large_tool_output_and_later_updates() {
        large_tool_output(false).await;
    }

    async fn large_tool_output(websocket: bool) {
        let rig = Rig::new(&[]).await;
        let (mut peer, _unused, _server) = pair(&rig, websocket).await;
        let session = ordinary_session(&rig, &mut peer).await;
        let text = "r".repeat(5 * 1024 * 1024);
        rig.config
            .event_sink
            .emit_durable(
                session.as_str().unwrap(),
                AgentEventKind::ToolCallEnd {
                    tool_call_id: "large-output".into(),
                    tool_name: "fixture".into(),
                    result: text.clone(),
                    is_error: false,
                    image_preview: None,
                },
            )
            .await
            .unwrap();
        let (large, _) = peer
            .until(|m| m["params"]["update"]["toolCallId"] == "large-output")
            .await;
        assert_eq!(
            large["params"]["update"]["content"][0]["content"]["text"].as_str(),
            Some(text.as_str())
        );
        peer.request(
            "fetch",
            "_querymt/session/toolContent",
            json!({"sessionId": session,
            "toolCallId": "large-output", "part": "result"}),
        )
        .await;
        assert_eq!(
            peer.result("fetch").await.0["content"].as_str(),
            Some(text.as_str())
        );
        peer.start_prompt("next", &session).await;
        let (result, updates) = peer.result("next").await;
        assert_eq!(result["stopReason"], "end_turn");
        assert!(
            updates.iter().any(
                |m| m["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
                    && m["params"]["update"]["content"]["text"] == "done"
            )
        );
    }

    #[tokio::test]
    async fn oversized_websocket_mcp_reply_does_not_close_connection() {
        oversized_mcp_reply(true).await;
    }

    #[tokio::test]
    async fn oversized_embedded_mcp_reply_does_not_close_connection() {
        oversized_mcp_reply(false).await;
    }

    async fn oversized_mcp_reply(websocket: bool) {
        let rig = Rig::build_with(&[], |builder| builder, crate::local_handle).await;
        let (mut a, mut b, _server) = pair(&rig, websocket).await;
        let (session, _) = setup(&rig, &mut a, &mut b).await;
        rig.provider.call_next("bad", "provider_probe", json!({}));
        a.start_prompt("bad-prompt", &session).await;
        let (call, _) = b.until(|m| m["method"] == "mcp/message").await;
        assert_eq!(call["params"]["method"], "tools/call");
        b.reply(
            &call,
            json!({"content": [{"type": "text", "text": "x".repeat(3 * 1024 * 1024)}]}),
        )
        .await;
        let (result, frames) = a.result("bad-prompt").await;
        assert_eq!(result["stopReason"], "end_turn");
        assert_failed_once(&frames, "bad");
        b.request("still-open", "initialize", json!({"protocolVersion": 1}))
            .await;
        b.result("still-open").await;
        rig.provider.call_next("good", "provider_probe", json!({}));
        a.start_prompt("good-prompt", &session).await;
        let (call, _) = b.until(|m| m["method"] == "mcp/message").await;
        b.reply(
            &call,
            json!({"content": [{"type": "text", "text": "still available"}]}),
        )
        .await;
        assert_eq!(a.result("good-prompt").await.0["stopReason"], "end_turn");
    }

    #[tokio::test]
    async fn attachment_refusal_reports_only_tool_policy() {
        let rig = Rig::build_with(
            &[],
            |builder| builder.with_denied_tools(["blocked.*".parse().unwrap()]),
            crate::local_handle,
        )
        .await;
        let session = rig.new_session(vec![]).await;
        let (mut peer, _, _) = pair(&rig, false).await;
        peer.request("init", "initialize", json!({"protocolVersion": 1}))
            .await;
        peer.result("init").await;

        let attach = |name| {
            json!({"sessionId": session, "server": {
                "type": "acp", "name": name, "serverId": name
            }})
        };
        peer.request("blocked", ATTACH, attach("blocked")).await;
        let (blocked, _) = peer
            .until(|m| m["id"] == "blocked" || m["method"] == "mcp/message")
            .await;
        assert_eq!(
            blocked["id"], "blocked",
            "refuse before discovery: {blocked}"
        );
        assert_eq!(blocked["error"]["code"], -32002, "{blocked}");
        assert_eq!(
            blocked["error"]["data"],
            json!({"reason": "tool_policy_denied"}),
            "{blocked}"
        );

        peer.request("failed", ATTACH, attach("allowed")).await;
        let (discover, _) = peer.until(|m| m["method"] == "mcp/message").await;
        assert_eq!(discover["params"]["method"], "server/discover");
        peer.send_frame(json!({"jsonrpc": "2.0", "id": discover["id"],
            "error": {"code": -32603, "message": "Private provider failure"}}))
            .await;
        let (failed, _) = peer.until(|m| m["id"] == "failed").await;
        assert_eq!(failed["error"]["code"], -32002, "{failed}");
        assert_eq!(failed["error"]["message"], blocked["error"]["message"]);
        assert!(failed["error"].get("data").is_none(), "{failed}");
    }

    #[tokio::test]
    async fn unanswered_native_cancellation_leaves_embedded_json_usable() {
        exercise_unanswered_native_json(false, false).await;
    }

    #[tokio::test]
    async fn unanswered_native_timeout_leaves_embedded_json_usable() {
        exercise_unanswered_native_json(false, true).await;
    }

    #[tokio::test]
    async fn unanswered_native_cancellation_leaves_websocket_usable() {
        exercise_unanswered_native_json(true, false).await;
    }

    #[tokio::test]
    async fn unanswered_native_timeout_leaves_websocket_usable() {
        exercise_unanswered_native_json(true, true).await;
    }

    async fn jump_clock(duration: Duration) {
        // Resume before awaiting socket I/O so Tokio cannot auto-advance its read timeout.
        tokio::time::pause();
        tokio::time::advance(duration).await;
        tokio::time::sleep(Duration::from_millis(2)).await;
        tokio::time::resume();
    }

    async fn exercise_unanswered_native_json(websocket: bool, time_out: bool) {
        let rig = Rig::build(&[], |builder| builder).await;
        let (mut peer, _unused, _server) = pair(&rig, websocket).await;
        peer.request("init", "initialize", json!({"protocolVersion": 1}))
            .await;
        assert_eq!(
            peer.result("init").await.0["agentCapabilities"]["mcpCapabilities"]["acp"],
            true
        );
        let mut sessions = Vec::new();
        for id in ["session-1", "session-2"] {
            peer.request(
                id,
                "session/new",
                json!({"cwd": rig.dir(), "mcpServers": [
                    {"type": "acp", "name": "project", "serverId": "p7"}
                ]}),
            )
            .await;
            peer.list_tool_with_ttl("native_probe", 120_000).await;
            let session = peer.result(id).await.0["sessionId"].clone();
            assert!(session.is_string());
            sessions.push(session);
        }
        let [first_session, sibling_session]: [_; 2] = sessions.try_into().unwrap();

        rig.provider
            .call_next("unanswered", "native_probe", json!({}));
        peer.start_prompt("first", &first_session).await;
        let (first, _) = peer.until(|f| f["method"] == "mcp/message").await;
        assert_eq!(first["params"]["method"], "tools/call");
        if time_out {
            jump_clock(Duration::from_secs(58)).await;
        }
        rig.provider.call_next("sibling", "native_probe", json!({}));
        peer.start_prompt("sibling", &sibling_session).await;
        let (sibling, _) = peer.until(|f| f["method"] == "mcp/message").await;
        assert_eq!(sibling["params"]["method"], "tools/call");
        assert_eq!(sibling["params"]["sessionId"], sibling_session);
        if time_out {
            jump_clock(Duration::from_secs(3)).await;
        } else {
            peer.send_frame(json!({"jsonrpc": "2.0", "method": "session/cancel",
                "params": {"sessionId": first_session}}))
                .await;
        }
        let mut failed = Vec::new();
        let mut stop = Value::Null;
        let mut hop_cancel = Value::Null;
        // Prompt completion and hop cancellation do not have a fixed wire order.
        for _ in 0..2 {
            let (frame, updates) = peer
                .until(|f| f["method"] == "$/cancel_request" || f["id"] == "first")
                .await;
            failed.extend(updates);
            if frame["method"] == "$/cancel_request" {
                hop_cancel = frame["params"]["requestId"].clone();
            } else {
                stop = frame["result"]["stopReason"].clone();
            }
        }
        assert_eq!(hop_cancel, first["id"]);
        assert_eq!(stop, if time_out { "end_turn" } else { "cancelled" });
        assert_failed_once(&failed, "unanswered");

        jump_clock(Duration::from_secs(3)).await;
        peer.request("ordinary", "_querymt/capabilities", json!({}))
            .await;
        peer.result("ordinary").await;
        peer.reply(
            &sibling,
            json!({"result":{"content":[{"type":"text","text":"sibling result"}]}}),
        )
        .await;
        let (reply, updates) = peer.result("sibling").await;
        assert_eq!(reply["stopReason"], "end_turn");
        assert!(
            updates
                .iter()
                .any(|f| f["params"]["update"]["toolCallId"] == "sibling"
                    && f["params"]["update"]["status"] == "completed")
        );

        rig.provider.call_next("new", "native_probe", json!({}));
        peer.start_prompt("new", &first_session).await;
        let (next, _) = peer.until(|f| f["method"] == "mcp/message").await;
        assert_eq!(next["params"]["method"], "tools/call");
        assert_ne!(next["id"], first["id"]);
        peer.send_frame(json!({"jsonrpc":"2.0", "id":first["id"],
            "error":{"code":-32002,"message":"late"}}))
            .await;
        peer.request("barrier", "_querymt/capabilities", json!({}))
            .await;
        let (_, before_reply) = peer.result("barrier").await;
        assert!(!before_reply.iter().any(|f| f["id"] == "new"));
        peer.reply(
            &next,
            json!({"result":{"content":[{"type":"text","text":"new result"}]}}),
        )
        .await;
        let (reply, updates) = peer.result("new").await;
        assert_eq!(reply["stopReason"], "end_turn");
        assert!(
            updates
                .iter()
                .any(|f| f["params"]["update"]["toolCallId"] == "new"
                    && f["params"]["update"]["status"] == "completed")
        );
        let seen = rig.provider.seen.lock();
        let latest = seen.last().unwrap().tool_results.last().unwrap();
        assert_eq!(latest.parts[0].as_text(), Some("new result"));
    }

    async fn pair(
        rig: &Rig,
        websocket: bool,
    ) -> (
        NativeJsonPeer,
        NativeJsonPeer,
        Option<AbortOnDropHandle<()>>,
    ) {
        if !websocket {
            let (a, a_rx) =
                super::super::websocket::EmbeddedAcpConnection::open(rig.handle.clone(), None)
                    .await;
            let (b, b_rx) =
                super::super::websocket::EmbeddedAcpConnection::open(rig.handle.clone(), None)
                    .await;
            return (
                NativeJsonPeer::Embedded(a, a_rx),
                NativeJsonPeer::Embedded(b, b_rx),
                None,
            );
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
        let app = router(rig.handle.clone());
        let server = AbortOnDropHandle::new(tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        }));
        let connect = || async {
            let (socket, _) = timeout(Duration::from_secs(5), connect_async(&url))
                .await
                .unwrap()
                .unwrap();
            NativeJsonPeer::WebSocket(socket)
        };
        (connect().await, connect().await, Some(server))
    }

    async fn rig(base: &std::path::Path) -> Rig {
        rig_with_permission_timeout(base, 2).await
    }

    async fn rig_with_permission_timeout(_base: &std::path::Path, seconds: u64) -> Rig {
        #[cfg(unix)]
        let base = [querymt_agent_kernel::test_utils::mcp_resume_rig::stdio(
            _base,
            "base",
            "base_probe",
        )];
        #[cfg(not(unix))]
        let base = [];
        let permissions: crate::config::PermissionsConfig = serde_json::from_value(json!({
            "ask": ["project.provider_probe"], "timeout_sec": seconds
        }))
        .unwrap();
        Rig::build_with(
            &base,
            |builder| builder.with_permissions(permissions.to_permissions()),
            crate::local_handle,
        )
        .await
    }

    async fn setup(rig: &Rig, a: &mut NativeJsonPeer, b: &mut NativeJsonPeer) -> (Value, Value) {
        for peer in [&mut *a, &mut *b] {
            peer.request("init", "initialize", json!({"protocolVersion": 1}))
                .await;
            assert_eq!(
                peer.result("init").await.0["agentCapabilities"]["mcpCapabilities"]["acp"],
                true
            );
        }
        a.request(
            "session",
            "session/new",
            json!({"cwd": rig.dir(), "mcpServers": [
                {"type": "acp", "name": "ordinary", "serverId": "same-id"}
            ]}),
        )
        .await;
        a.list_tool("ordinary_probe").await;
        let session = a.result("session").await.0["sessionId"].clone();
        assert!(session.is_string());
        assert_provider_method_listing(b, true).await;
        b.request(
            "attach",
            ATTACH,
            json!({"sessionId": session, "server": {
                "type": "acp", "name": "project", "serverId": "same-id"
            }}),
        )
        .await;
        b.list_tool("provider_probe").await;
        let (result, before) = b.result("attach").await;
        assert_no_session_delivery(&before);
        let attachment = result["attachmentId"].clone();
        assert!(attachment.is_string());
        (session, attachment)
    }

    async fn assert_provider_method_listing(peer: &mut NativeJsonPeer, expected: bool) {
        peer.request("capabilities", "_querymt/capabilities", json!({}))
            .await;
        let (report, before) = peer.result("capabilities").await;
        assert_no_session_delivery(&before);
        let methods = report["methods"].as_array().expect("capabilities methods");
        for wire_name in [ATTACH, DETACH] {
            let normalized = wire_name.strip_prefix('_').unwrap();
            assert_eq!(
                methods
                    .iter()
                    .filter(|method| *method == normalized)
                    .count(),
                usize::from(expected),
                "{normalized}: {methods:?}"
            );
            assert!(!methods.contains(&json!(wire_name)));
        }
    }

    #[tokio::test]
    async fn stock_clients_discover_both_methods_on_json() {
        for websocket in [false, true] {
            let base = tempfile::tempdir().unwrap();
            let rig = rig(base.path()).await;
            let (mut a, mut b, _server) = pair(&rig, websocket).await;
            assert_provider_method_listing(&mut b, false).await;
            let (session, attachment) = setup(&rig, &mut a, &mut b).await;
            b.request(
                "detach",
                DETACH,
                json!({"sessionId": session, "attachmentId": attachment}),
            )
            .await;
            assert_eq!(b.result("detach").await.0, json!({}));
            assert!(!has(
                &rig.offered(session.as_str().unwrap()).await,
                "provider_probe"
            ));
        }
    }

    #[tokio::test]
    async fn provider_joins_without_taking_control_permission_belongs_to_the_session_provider_reference_is_not_setup()
     {
        for websocket in [false, true] {
            let base = tempfile::tempdir().unwrap();
            let rig = rig(base.path()).await;
            let (mut a, mut b, _server) = pair(&rig, websocket).await;
            let (session, attachment) = setup(&rig, &mut a, &mut b).await;
            let id = session.as_str().unwrap();
            let offered = rig.offered(id).await;
            assert!(has(&offered, "ordinary_probe") && has(&offered, "provider_probe"));
            a.request(
                "resume",
                "session/resume",
                json!({"sessionId": session, "cwd": rig.dir(), "mcpServers": []}),
            )
            .await;
            a.result("resume").await;
            let offered = rig.offered(id).await;
            assert!(!has(&offered, "ordinary_probe") && has(&offered, "provider_probe"));
            #[cfg(unix)]
            assert!(has(&offered, "base_probe"));

            rig.provider
                .call_next("unanswered", "provider_probe", json!({"value": 7}));
            a.start_prompt("unanswered", &session).await;
            let permission = a.permission(&session, "unanswered").await;
            b.reply(&permission, selected("allow_once")).await;
            b.assert_provider_only().await;
            let (result, frames) = a.result("unanswered").await;
            assert_eq!(result["stopReason"], "end_turn");
            assert_failed_once(&frames, "unanswered");
            b.assert_provider_only().await;

            rig.provider
                .call_next("fresh", "provider_probe", json!({"value": 9}));
            a.start_prompt("fresh", &session).await;
            let permission = a.permission(&session, "fresh").await;
            a.reply(&permission, selected("allow_once")).await;
            let (call, before) = b.until(|m| m["method"] == "mcp/message").await;
            assert_no_session_delivery(&before);
            assert_eq!(call["params"]["method"], "tools/call");
            assert_eq!(call["params"]["params"]["name"], "provider_probe");
            assert_eq!(call["params"]["params"]["arguments"], json!({"value": 9}));
            assert_unattributed(&call);
            b.send_frame(json!({"jsonrpc": "2.0", "id": call["id"], "error": {
                "code": -32602, "message": "Attribution required"
            }}))
            .await;
            let (result, frames) = a.result("fresh").await;
            assert_eq!(result["stopReason"], "end_turn");
            assert_failed_once(&frames, "fresh");
            b.assert_provider_only().await;
            b.request(
                "detach",
                DETACH,
                json!({"sessionId": session, "attachmentId": attachment}),
            )
            .await;
            assert_eq!(b.result("detach").await.0, json!({}));
            assert!(!has(&rig.offered(id).await, "provider_probe"));
        }
    }

    #[derive(Clone, Copy)]
    enum Loss {
        BeforeApproval,
        ChannelDuringCall,
        RegistrationDuringCall,
    }

    #[tokio::test]
    async fn provider_drops_during_a_turn() {
        for websocket in [false, true] {
            for loss in [
                Loss::BeforeApproval,
                Loss::ChannelDuringCall,
                Loss::RegistrationDuringCall,
            ] {
                exercise_provider_loss(websocket, loss).await;
            }
        }
    }

    async fn exercise_provider_loss(websocket: bool, loss: Loss) {
        let base = tempfile::tempdir().unwrap();
        // Keep approval pending beyond the wire wait: a timeout can trigger a
        // model refresh whose toolsChanged would mask a missing revocation hint.
        let rig = rig_with_permission_timeout(base.path(), 30).await;
        let (mut a, mut b, _server) = pair(&rig, websocket).await;
        let (session, _) = setup(&rig, &mut a, &mut b).await;
        // Consume the attach hint before waiting for a second hint from revocation.
        a.until(|m| m["method"] == TOOLS_CHANGED).await;
        rig.provider
            .call_next("pending", "provider_probe", json!({}));
        a.start_prompt("pending", &session).await;
        let permission = a.permission(&session, "pending").await;
        let grant_first = !matches!(loss, Loss::BeforeApproval);
        let call = if grant_first {
            a.reply(&permission, selected("allow_once")).await;
            let (call, _) = b.until(|m| m["method"] == "mcp/message").await;
            assert_eq!(call["params"]["method"], "tools/call");
            Some(call)
        } else {
            None
        };
        let mut live_peer = Some(b);
        if matches!(loss, Loss::RegistrationDuringCall) {
            live_peer
                .as_mut()
                .unwrap()
                .send_frame(json!({"jsonrpc": "2.0", "id": call.unwrap()["id"],
                    "error": {"code": -32002, "message": "Registration released"}}))
                .await;
        } else {
            drop(live_peer.take());
        }
        let (hint, mut frames) = a.until(|m| m["method"] == TOOLS_CHANGED).await;
        assert_eq!(hint["params"]["session_id"], session);
        if !grant_first {
            a.reply(&permission, selected("allow_once")).await;
        }
        let result = if let Some(response) = frames.iter().find(|m| m["id"] == "pending") {
            response["result"].clone()
        } else {
            let (result, later) = a.result("pending").await;
            frames.extend(later);
            result
        };
        assert_eq!(result["stopReason"], "end_turn");
        assert_failed_once(&frames, "pending");
        a.request(
            "inventory",
            "_querymt/session/tools",
            json!({"sessionId": session}),
        )
        .await;
        let (inventory, _) = a.result("inventory").await;
        let servers = inventory["servers"].as_array().unwrap();
        assert!(servers.iter().any(|server| server["name"] == "ordinary"));
        assert!(!servers.iter().any(|server| server["name"] == "project"));
        a.start_prompt("next", &session).await;
        assert_eq!(a.result("next").await.0["stopReason"], "end_turn");
        assert!(has(&rig.provider.last_tools(), "ordinary_probe"));
        assert!(!has(&rig.provider.last_tools(), "provider_probe"));
        if let Some(b) = live_peer.as_mut() {
            b.assert_provider_only().await;
        }
    }
}

async fn load_embedded_session(
    connection: &super::websocket::EmbeddedAcpConnection,
    rx: &mut mpsc::Receiver<String>,
    session_id: &str,
) {
    connection
        .receive_json(
            &serde_json::json!({
                "jsonrpc": "2.0", "id": "load", "method": "session/load",
                "params": {"sessionId": session_id, "cwd": "/tmp", "mcpServers": []}
            })
            .to_string(),
        )
        .await
        .unwrap();
    let loaded = embedded_messages_until(rx, |m| m["id"] == "load").await;
    assert!(loaded.last().unwrap()["error"].is_null(), "{loaded:?}");
}

#[tokio::test]
async fn disconnect_interrupts_pending_work_on_embedded_json() {
    pending_embedded_disconnect(true).await;
}

#[tokio::test]
async fn disconnect_interrupts_pending_work_on_embedded_json_drop() {
    pending_embedded_disconnect(false).await;
}

async fn pending_embedded_disconnect(explicit_close: bool) {
    use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;
    use serde_json::json;

    let rig = Rig::new(&[]).await;
    let (mut connection, mut rx) =
        super::websocket::EmbeddedAcpConnection::open(rig.handle.clone(), None).await;
    connection
        .receive_json(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": 1}})
            .to_string(),
        )
        .await
        .unwrap();
    let initialized = embedded_messages_until(&mut rx, |m| m["id"] == 1).await;
    assert!(initialized.last().unwrap()["result"].is_object());

    connection
        .receive_json(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
            "params": {"cwd": rig.dir(), "mcpServers": [
                {"type": "acp", "name": "project", "serverId": "p7"}
            ]}})
            .to_string(),
        )
        .await
        .unwrap();
    let frames =
        embedded_messages_until(&mut rx, |m| m["method"] == "mcp/message" || m["id"] == 2).await;
    let discover = frames.last().unwrap();
    assert_eq!(
        discover["params"]["method"], "server/discover",
        "{discover}"
    );
    assert!(discover["params"].get("sessionId").is_none());
    if explicit_close {
        connection.close().await;
    }
    drop(connection);
    let tail = timeout(Duration::from_secs(5), async {
        let mut tail = Vec::new();
        while let Some(frame) = rx.recv().await {
            tail.push(serde_json::from_str::<serde_json::Value>(&frame).unwrap());
        }
        tail
    })
    .await
    .expect("disconnect stops dispatch and releases the output producer");
    assert!(!tail.iter().any(|frame| frame["method"] == "mcp/message"));
}

#[tokio::test]
async fn disconnect_interrupts_pending_work_on_websocket() {
    pending_websocket_disconnect(true).await;
}

#[tokio::test]
async fn disconnect_interrupts_pending_work_on_websocket_eof() {
    pending_websocket_disconnect(false).await;
}

async fn pending_websocket_disconnect(close_handshake: bool) {
    use futures_util::{SinkExt, StreamExt};
    use querymt_agent_kernel::test_utils::mcp_resume_rig::{Rig, has};
    use serde_json::{Value, json};
    use std::net::SocketAddr;
    use tokio::net::TcpListener;
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    use tokio_util::task::AbortOnDropHandle;

    let rig = Rig::new(&[]).await;
    let session = rig.new_session(vec![]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/acp/ws", listener.local_addr().unwrap());
    let app = router(rig.handle.clone());
    let _server = AbortOnDropHandle::new(tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    }));
    let (mut socket, _) = timeout(Duration::from_secs(5), connect_async(&url))
        .await
        .unwrap()
        .unwrap();
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": 1}});
    socket
        .send(Message::Text(init.to_string().into()))
        .await
        .unwrap();
    let initialized: Value = timeout(Duration::from_secs(5), async {
        let msg = socket.next().await.unwrap().unwrap();
        serde_json::from_str(msg.to_text().unwrap()).unwrap()
    })
    .await
    .unwrap();
    assert!(initialized["result"].is_object(), "{initialized}");
    let resume = json!({"jsonrpc": "2.0", "id": 2, "method": "session/resume",
    "params": {"sessionId": session, "cwd": rig.dir(), "mcpServers": [
        {"type": "acp", "name": "project", "serverId": "p7"}
    ]}});
    socket
        .send(Message::Text(resume.to_string().into()))
        .await
        .unwrap();
    let discover: Value = timeout(Duration::from_secs(5), async {
        loop {
            let msg = socket.next().await.unwrap().unwrap();
            let frame: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
            if frame["method"] == "mcp/message" || frame["id"] == 2 {
                return frame;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        discover["params"]["method"], "server/discover",
        "{discover}"
    );
    assert!(discover["params"].get("sessionId").is_none());
    if close_handshake {
        socket.close(None).await.unwrap();
    }
    drop(socket);
    let tools = timeout(Duration::from_secs(5), rig.offered(&session))
        .await
        .expect("disconnect releases the resume mutation permit");
    assert!(!has(&tools, "native_probe"));
}

#[tokio::test]
async fn embedded_connections_restore_surviving_bridge_after_close() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let session_id = fixture
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new("/tmp"))
        .await
        .unwrap()
        .session_id
        .to_string();
    let server = super::websocket::EmbeddedAcpServer::new(fixture.handle.clone());
    let ((mut first, mut first_rx), (mut second, mut second_rx)) =
        tokio::join!(server.open(None), server.open(None));
    drop(server);
    load_embedded_session(&first, &mut first_rx, &session_id).await;
    let first_bridge = fixture.config.session_bridges.lock().unwrap()[&session_id]
        .bridge
        .clone();
    load_embedded_session(&second, &mut second_rx, &session_id).await;
    let second_bridge = fixture.config.session_bridges.lock().unwrap()[&session_id]
        .bridge
        .clone();
    assert_ne!(first_bridge.connection_id(), second_bridge.connection_id());

    second.close().await;
    second.close().await;
    let restored = fixture
        .config
        .session_bridges
        .lock()
        .unwrap()
        .get(&session_id)
        .expect("surviving embedded connection must regain the session bridge")
        .bridge
        .clone();
    assert!(Arc::ptr_eq(
        &restored.connection_state().unwrap(),
        &first_bridge.connection_state().unwrap(),
    ));
    let request = permission_request_for_test(&session_id, "after-close");
    let permission = tokio::spawn(async move { restored.request_permission(request).await });
    let messages = embedded_messages_until(&mut first_rx, |m| {
        m["method"] == "session/request_permission"
    })
    .await;
    first
        .receive_json(
            &serde_json::json!({
                "jsonrpc": "2.0", "id": messages.last().unwrap()["id"],
                "result": selected("allow_once")
            })
            .to_string(),
        )
        .await
        .unwrap();
    let response = timeout(Duration::from_secs(2), permission)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(
        response.outcome,
        RequestPermissionOutcome::Selected(selected) if selected.option_id.0.as_ref() == "allow_once"
    ));
    first.close().await;
    first.close().await;
    assert!(
        !fixture
            .config
            .session_bridges
            .lock()
            .unwrap()
            .contains_key(&session_id)
    );
}

#[tokio::test]
async fn embedded_drop_restores_surviving_bridge() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let session_id = fixture
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new("/tmp"))
        .await
        .unwrap()
        .session_id
        .to_string();
    let server = super::websocket::EmbeddedAcpServer::new(fixture.handle.clone());
    let (mut first, mut first_rx) = server.open(None).await;
    let (second, mut second_rx) = server.open(None).await;
    load_embedded_session(&first, &mut first_rx, &session_id).await;
    let first_state = fixture.config.session_bridges.lock().unwrap()[&session_id]
        .bridge
        .connection_state()
        .unwrap();
    load_embedded_session(&second, &mut second_rx, &session_id).await;
    let second_state = fixture.config.session_bridges.lock().unwrap()[&session_id]
        .bridge
        .connection_state()
        .unwrap();

    drop(second);
    let restored = timeout(Duration::from_secs(2), async {
        loop {
            let bridge = fixture
                .config
                .session_bridges
                .lock()
                .unwrap()
                .get(&session_id)
                .map(|route| route.bridge.clone());
            if let Some(bridge) = bridge
                && bridge
                    .connection_state()
                    .is_some_and(|state| Arc::ptr_eq(&state, &first_state))
            {
                break bridge;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("drop cleanup restores the surviving bridge");
    assert!(!second_state.is_active());

    let request = permission_request_for_test(&session_id, "after-drop");
    let permission = tokio::spawn(async move { restored.request_permission(request).await });
    let messages = embedded_messages_until(&mut first_rx, |m| {
        m["method"] == "session/request_permission"
    })
    .await;
    first
        .receive_json(
            &serde_json::json!({
                "jsonrpc": "2.0", "id": messages.last().unwrap()["id"],
                "result": selected("allow_once")
            })
            .to_string(),
        )
        .await
        .unwrap();
    let response = timeout(Duration::from_secs(2), permission)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(
        response.outcome,
        RequestPermissionOutcome::Selected(selected) if selected.option_id.0.as_ref() == "allow_once"
    ));
    first.close().await;
}

#[tokio::test]
async fn embedded_drop_unselected_then_close_active_leaves_no_dead_bridge() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let session_id = fixture
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new("/tmp"))
        .await
        .unwrap()
        .session_id
        .to_string();
    let server = super::websocket::EmbeddedAcpServer::new(fixture.handle.clone());
    let (first, mut first_rx) = server.open(None).await;
    let (mut second, mut second_rx) = server.open(None).await;
    load_embedded_session(&first, &mut first_rx, &session_id).await;
    let first_state = fixture.config.session_bridges.lock().unwrap()[&session_id]
        .bridge
        .connection_state()
        .unwrap();
    load_embedded_session(&second, &mut second_rx, &session_id).await;

    drop(first);
    second.close().await;
    drop(second);
    timeout(Duration::from_secs(2), async {
        loop {
            let route_removed = !fixture
                .config
                .session_bridges
                .lock()
                .unwrap()
                .contains_key(&session_id);
            if route_removed && !first_state.is_active() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("drop cleanup prevents restoring a dead subscriber after active close");
}

#[tokio::test]
async fn embedded_concurrent_closes_restore_third_connection_bridge() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let session_id = fixture
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new("/tmp"))
        .await
        .unwrap()
        .session_id
        .to_string();
    let server = super::websocket::EmbeddedAcpServer::new(fixture.handle.clone());
    let (mut first, mut first_rx) = server.open(None).await;
    let (mut survivor, mut survivor_rx) = server.open(None).await;
    let (mut last, mut last_rx) = server.open(None).await;
    load_embedded_session(&first, &mut first_rx, &session_id).await;
    load_embedded_session(&survivor, &mut survivor_rx, &session_id).await;
    let survivor_bridge = fixture.config.session_bridges.lock().unwrap()[&session_id]
        .bridge
        .clone();
    load_embedded_session(&last, &mut last_rx, &session_id).await;

    tokio::join!(first.close(), last.close());
    let restored = fixture.config.session_bridges.lock().unwrap()[&session_id]
        .bridge
        .clone();
    assert!(Arc::ptr_eq(
        &restored.connection_state().unwrap(),
        &survivor_bridge.connection_state().unwrap(),
    ));
    first.close().await;
    last.close().await;
    survivor.close().await;
}

#[tokio::test]
async fn embedded_connection_dispatches_sessions_and_streams_before_prompt_response() {
    let (fixture, _) = prompt_fixture().await;
    let (mut connection, mut rx) =
        super::websocket::EmbeddedAcpConnection::open(fixture.handle.clone(), None).await;
    assert!(connection.receive_json("not JSON").await.is_err());
    connection
        .receive_json(
            &serde_json::json!({
                "jsonrpc": "2.0", "id": "init", "method": "initialize",
                "params": {"protocolVersion": 1, "clientCapabilities": {}}
            })
            .to_string(),
        )
        .await
        .unwrap();
    let initialized = embedded_messages_until(&mut rx, |m| m["id"] == "init").await;
    assert_eq!(initialized.last().unwrap()["result"]["protocolVersion"], 1);
    connection
        .receive_json(
            &serde_json::json!({
                "jsonrpc": "2.0", "id": "new", "method": "session/new",
                "params": {"cwd": fixture._tempdir.path(), "mcpServers": []}
            })
            .to_string(),
        )
        .await
        .unwrap();
    let created = embedded_messages_until(&mut rx, |m| m["id"] == "new").await;
    let result = &created.last().unwrap()["result"];
    let session_id = result["sessionId"]
        .as_str()
        .expect("session id")
        .to_string();
    assert!(
        result["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["id"] == "model")
    );

    connection
        .receive_json(
            &serde_json::json!({
                "jsonrpc": "2.0", "id": "prompt", "method": "session/prompt",
                "params": {"sessionId": session_id, "prompt": [{"type": "text", "text": "hello"}]}
            })
            .to_string(),
        )
        .await
        .unwrap();
    let messages = embedded_messages_until(&mut rx, |m| m["id"] == "prompt").await;
    assert!(messages.last().unwrap()["error"].is_null(), "{messages:?}");
    let text: String = messages
        .iter()
        .filter_map(|m| {
            (m["method"] == "session/update"
                && m["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
                .then(|| m["params"]["update"]["content"]["text"].as_str())
                .flatten()
        })
        .collect();
    assert_eq!(
        text, "held reply",
        "assistant text precedes prompt completion"
    );
    for method in ["session/load", "session/resume"] {
        connection
            .receive_json(&serde_json::json!({
                "jsonrpc": "2.0", "id": method, "method": method,
                "params": {"sessionId": session_id, "cwd": fixture._tempdir.path(), "mcpServers": []}
            }).to_string())
            .await.unwrap();
        let loaded = embedded_messages_until(&mut rx, |m| m["id"] == method).await;
        let response = loaded.last().unwrap();
        assert!(response["error"].is_null(), "{response}");
        assert!(response["result"]["configOptions"].is_array());
    }
    let marker = serde_json::json!({"jsonrpc": "2.0", "method": "embedding/marker"});
    connection.send_json(marker.to_string()).await.unwrap();
    let sent = embedded_messages_until(&mut rx, |m| m["method"] == "embedding/marker").await;
    assert_eq!(sent.last().unwrap(), &marker);
    connection.close().await;
    connection.close().await;
    drop(connection);
    timeout(Duration::from_secs(2), async {
        while rx.recv().await.is_some() {}
    })
    .await
    .expect("close cancels owned forwarders and bridge");
}

#[tokio::test]
async fn embedded_question_tool_round_trip_with_an_observer() {
    use crate::test_utils::{MockChatResponse, MockLlmProvider, SharedLlmProvider, TestAgent};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut provider = MockLlmProvider::new();
    let calls = AtomicUsize::new(0);
    provider.expect_chat_with_tools().returning(move |_, _| {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(MockChatResponse::with_tools(
                "Choose an option",
                vec![querymt::ToolCall {
                    id: "question-tool".into(),
                    call_type: "function".into(),
                    function: querymt::FunctionCall {
                        name: "question".into(),
                        arguments: serde_json::json!({"questions": [{
                            "question": "Which option?", "header": "Choice",
                            "options": [{"label": "A", "description": "First option"}]
                        }]})
                        .to_string(),
                    },
                }],
            )
            .into())
        } else {
            Ok(MockChatResponse::text_only("Answer received").into())
        }
    });
    let fixture = TestAgent::with_mock_provider(SharedLlmProvider::new(provider, vec![])).await;
    let session_id = fixture
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            fixture._tempdir.path(),
        ))
        .await
        .unwrap()
        .session_id
        .to_string();
    let server = super::websocket::EmbeddedAcpServer::new(fixture.handle.clone());
    let (mut observer, mut observer_rx) = server.open(None).await;
    let (mut controller, mut controller_rx) = server.open(None).await;
    for (connection, rx) in [
        (&observer, &mut observer_rx),
        (&controller, &mut controller_rx),
    ] {
        connection.receive_json(&serde_json::json!({
            "jsonrpc": "2.0", "id": "init", "method": "initialize",
            "params": {"protocolVersion": 1, "clientCapabilities": {"elicitation": {"form": {}}}}
        }).to_string()).await.unwrap();
        embedded_messages_until(rx, |m| m["id"] == "init").await;
    }
    load_embedded_session(&observer, &mut observer_rx, &session_id).await;
    controller
        .receive_json(
            &serde_json::json!({
                "jsonrpc": "2.0", "id": "prompt", "method": "session/prompt",
                "params": {"sessionId": session_id, "prompt": [{"type": "text", "text": "Ask me"}]}
            })
            .to_string(),
        )
        .await
        .unwrap();
    let messages =
        embedded_messages_until(&mut controller_rx, |m| m["method"] == "elicitation/create").await;
    let question = messages.last().unwrap();
    assert_eq!(question["params"]["sessionId"], session_id);
    assert_eq!(question["params"]["message"], "Which option?");
    // Loading the busy session remains observation, not an interaction takeover.
    observer.receive_json(&serde_json::json!({
        "jsonrpc": "2.0", "id": "reload", "method": "session/load",
        "params": {"sessionId": session_id, "cwd": fixture._tempdir.path(), "mcpServers": []}
    }).to_string()).await.unwrap();
    let observed = embedded_messages_until(&mut observer_rx, |m| m["id"] == "reload").await;
    assert!(observed.last().unwrap()["error"].is_null());
    assert!(observed.iter().all(|m| m["method"] != "elicitation/create"
        && m["method"]
            != crate::control::elicitation_recovery::ELICITATION_RECOVERY_AUTHORITY_NOTIFICATION));
    assert!(
        observed
            .iter()
            .any(|m| m["params"]["update"]["sessionUpdate"] == "tool_call")
    );
    controller
        .receive_json(
            &serde_json::json!({
                "jsonrpc": "2.0", "id": question["id"],
                "result": {"action": "accept", "content": {"q0": "A"}}
            })
            .to_string(),
        )
        .await
        .unwrap();
    let completed = embedded_messages_until(&mut controller_rx, |m| m["id"] == "prompt").await;
    assert!(
        completed.last().unwrap()["error"].is_null(),
        "{completed:?}"
    );
    assert_eq!(
        completed.last().unwrap()["result"]["stopReason"],
        "end_turn"
    );
    assert!(completed.iter().any(
        |m| m["params"]["update"]["sessionUpdate"] == "tool_call_update"
            && m["params"]["update"]["status"] == "completed"
    ));
    assert!(
        fixture
            .handle
            .pending_elicitations()
            .lock()
            .await
            .is_empty()
    );
    controller.close().await;
    observer.close().await;
}

#[tokio::test]
async fn embedded_connection_routes_permission_and_form_response_envelopes() {
    let (fixture, session_id) = prompt_fixture().await;
    let (mut connection, mut rx) =
        super::websocket::EmbeddedAcpConnection::open(fixture.handle.clone(), None).await;
    connection.receive_json(&serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": 1, "clientCapabilities": {"elicitation": {"form": {}}}}
    }).to_string()).await.unwrap();
    embedded_messages_until(&mut rx, |m| m["id"] == 1).await;
    let permission =
        register_permission_for_test(&fixture, &session_id, "embedded-permission").await;
    connection.receive_json(&serde_json::json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/load",
        "params": {"sessionId": session_id, "cwd": fixture._tempdir.path(), "mcpServers": []}
    }).to_string()).await.unwrap();
    let messages =
        embedded_messages_until(&mut rx, |m| m["method"] == "session/request_permission").await;
    let request = messages.last().unwrap();
    assert_eq!(request["params"]["sessionId"], session_id);
    connection
        .receive_json(
            &serde_json::json!({
                "jsonrpc": "2.0", "id": request["id"], "result": selected("allow_once")
            })
            .to_string(),
        )
        .await
        .unwrap();
    let answer = timeout(Duration::from_secs(2), permission)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answer.action, ElicitationAction::Accept);

    let (form_tx, form_rx) = oneshot::channel();
    insert_pending_elicitation(
        &fixture.handle.pending_elicitations(),
        "embedded-form".into(),
        session_id.clone(),
        form_tx,
    )
    .await;
    fixture
        .config
        .event_sink
        .fanout()
        .publish(elicitation_event(&session_id, "embedded-form"));
    let messages = embedded_messages_until(&mut rx, |m| m["method"] == "elicitation/create").await;
    let request = messages.last().unwrap();
    assert_eq!(
        request["params"]["_meta"]["querymt"]["elicitation_id"],
        "embedded-form"
    );
    connection
        .receive_json(
            &serde_json::json!({
                "jsonrpc": "2.0", "id": request["id"],
                "result": {"action": "accept", "content": {"q0": "A"}}
            })
            .to_string(),
        )
        .await
        .unwrap();
    let answer = timeout(Duration::from_secs(2), form_rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answer.action, ElicitationAction::Accept);
    assert_eq!(answer.content, Some(serde_json::json!({"q0": "A"})));
    connection.close().await;
}

#[tokio::test]
async fn embedded_connection_returns_unsent_json_and_drop_stops_output() {
    let fixture = crate::test_utils::TestAgent::new().await;
    let (mut connection, rx) =
        super::websocket::EmbeddedAcpConnection::open(fixture.handle.clone(), None).await;
    drop(rx);
    let unsent = "host response".to_string();
    assert_eq!(
        connection.send_json(unsent.clone()).await.unwrap_err().0,
        unsent
    );
    connection.close().await;
    connection.close().await;
    let (connection, mut rx) =
        super::websocket::EmbeddedAcpConnection::open(fixture.handle.clone(), None).await;
    drop(connection);
    assert!(
        timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .is_none()
    );
}
