use super::*;
use crate::events::AgentEventKind;

async fn session_with_runs(f: &RealStorageHandleFixture, runs: usize) -> String {
    let session = f
        .handle
        .new_session(crate::acp::protocol::NewSessionRequest::new(
            std::path::PathBuf::new(),
        ))
        .await
        .unwrap();
    let id = session.session_id.to_string();
    let sink = f.handle.config.event_sink.clone();
    for n in 0..runs {
        sink.emit_durable(
            &id,
            AgentEventKind::RunStarted {
                run_id: format!("r{n}"),
                origin: "interactive".into(),
            },
        )
        .await
        .unwrap();
        sink.emit_durable(
            &id,
            AgentEventKind::PromptReceived {
                slash_command: None,
                content: format!("prompt {n}"),
                message_id: None,
            },
        )
        .await
        .unwrap();
        sink.emit_durable(
            &id,
            AgentEventKind::ToolCallEnd {
                tool_call_id: format!("t{n}"),
                tool_name: "shell".into(),
                is_error: false,
                result: format!("result {n} {}", "x".repeat(40 * 1024)),
                image_preview: None,
            },
        )
        .await
        .unwrap();
    }
    id
}

async fn call(
    f: &RealStorageHandleFixture,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, agent_client_protocol::Error> {
    f.handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            method,
            raw_params(&params.to_string()),
        ))
        .await
        .map(|r| serde_json::from_str(r.0.get()).unwrap())
}

const LOOKUP: &str = "querymt/session/lookup";

#[tokio::test]
async fn an_exact_batch_resolves_unloaded_sessions() {
    use crate::session::domain::ForkOrigin;
    use crate::session::store::{RemoteSessionBookmark, SessionStore};
    use serde_json::json;
    let f = RealStorageHandleFixture::new().await;
    let root = f
        .storage
        .create_session(Some("Root".into()), None, None, None)
        .await
        .unwrap();
    let fork = f
        .storage
        .create_session(
            None,
            None,
            Some(root.public_id.clone()),
            Some(ForkOrigin::User),
        )
        .await
        .unwrap();
    let delegate = f
        .storage
        .create_session(
            None,
            None,
            Some(root.public_id.clone()),
            Some(ForkOrigin::Delegation),
        )
        .await
        .unwrap();
    let remote_id = uuid::Uuid::now_v7().to_string();
    f.storage
        .save_remote_session_bookmark(&RemoteSessionBookmark {
            session_id: remote_id.clone(),
            node_id: "offline-owner".into(),
            peer_label: "Remote host".into(),
            cwd: None,
            created_at: 0,
            title: None,
            fork_origin: None,
        })
        .await
        .unwrap();
    let capabilities = call(&f, "querymt/capabilities", json!({})).await.unwrap();
    assert!(
        capabilities["methods"]
            .as_array()
            .unwrap()
            .contains(&json!(LOOKUP))
    );
    let response = call(&f, LOOKUP, json!({"sessionIds": [root.public_id.to_ascii_uppercase(), root.public_id, fork.public_id, delegate.public_id, remote_id]})).await.unwrap();
    let results = response["sessions"].as_array().unwrap();
    assert_eq!(results.len(), 4);
    assert_eq!(results[0]["sessionId"], root.public_id);
    assert_eq!(results[0]["title"], "Root");
    assert_eq!(results[1]["forkOrigin"], "user");
    assert_eq!(results[2]["forkOrigin"], "delegation");
    assert_eq!(results[3]["location"], "remote");
    assert_eq!(results[3]["owner"]["nodeId"], "offline-owner");
    assert!(
        results
            .iter()
            .all(|r| r["status"] == "found" && r.get("lastTurn").is_none())
    );
}

#[tokio::test]
async fn missing_and_conflicting_ids_do_not_fail_a_batch() {
    use crate::session::store::{RemoteSessionBookmark, SessionStore};
    use serde_json::json;
    let f = RealStorageHandleFixture::new().await;
    let local = f
        .storage
        .create_session(None, None, None, None)
        .await
        .unwrap();
    let collision = f
        .storage
        .create_session(None, None, None, None)
        .await
        .unwrap();
    f.storage
        .save_remote_session_bookmark(&RemoteSessionBookmark {
            session_id: collision.public_id.clone(),
            node_id: "owner".into(),
            peer_label: "owner".into(),
            cwd: None,
            created_at: 0,
            title: Some("not disclosed".into()),
            fork_origin: None,
        })
        .await
        .unwrap();
    let missing = uuid::Uuid::now_v7().to_string();
    let result = call(
        &f,
        LOOKUP,
        json!({"sessionIds": [missing, collision.public_id, local.public_id]}),
    )
    .await
    .unwrap();
    assert_eq!(
        result["sessions"][0],
        json!({"sessionId": missing, "status": "notFound"})
    );
    assert_eq!(
        result["sessions"][1],
        json!({"sessionId": collision.public_id, "status": "ambiguous"})
    );
    assert_eq!(result["sessions"][2]["status"], "found");
}

#[tokio::test]
async fn invalid_lookup_request_is_rejected() {
    use serde_json::json;
    let f = RealStorageHandleFixture::new().await;
    let id = uuid::Uuid::now_v7().to_string();
    for params in [
        json!({"sessionIds": []}),
        json!({"sessionIds": [&id[..8]]}),
        json!({"sessionIds": vec![id.clone(); 65]}),
        json!({"sessionIds": [id, id], "includeLastTurn": true}),
    ] {
        assert_eq!(
            call(&f, LOOKUP, params).await.unwrap_err().code,
            agent_client_protocol::Error::invalid_params().code
        );
    }
}

async fn stored_turn(
    f: &RealStorageHandleFixture,
    session: &str,
    id: &str,
    outcome: Option<&str>,
    text: String,
) {
    use AgentEventKind::*;
    let mut events = vec![
        RunStarted {
            run_id: id.into(),
            origin: "interactive".into(),
        },
        PromptReceived {
            message_id: Some(id.into()),
            content: text,
            slash_command: None,
        },
        PromptReceived {
            message_id: Some(format!("steer-{id}")),
            content: "steering text".into(),
            slash_command: None,
        },
        AssistantMessageStored {
            content: format!("reply {id}"),
            thinking: Some("hidden reasoning".into()),
            reasoning_parts: vec![],
            message_id: None,
        },
    ];
    if let Some(outcome) = outcome {
        events.push(RunCompleted {
            run_id: id.into(),
            outcome: outcome.into(),
            stop_type: None,
            reason: None,
        });
    }
    for event in events {
        f.handle
            .config
            .event_sink
            .emit_durable(session, event)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn preview_pairs_the_prompt_and_final_reply_of_the_latest_completed_run() {
    use crate::session::store::SessionStore;
    use serde_json::json;
    let f = RealStorageHandleFixture::new().await;
    let id = f
        .storage
        .create_session(None, None, None, None)
        .await
        .unwrap()
        .public_id;
    stored_turn(
        &f,
        &id,
        "complete",
        Some("completed"),
        format!("{}  \n{}", "hello", "\u{e9}".repeat(200)),
    )
    .await;
    stored_turn(&f, &id, "failed", Some("failed"), "not visible".into()).await;
    stored_turn(&f, &id, "active", None, "unfinished".into()).await;
    let result = call(
        &f,
        LOOKUP,
        json!({"sessionIds": [id], "includeLastTurn": true}),
    )
    .await
    .unwrap();
    let turn = &result["sessions"][0]["lastTurn"];
    assert_eq!(turn["replyExcerpt"], "reply complete");
    let prompt = turn["promptExcerpt"].as_str().unwrap();
    assert!(prompt.starts_with("hello ") && prompt.ends_with('\u{e9}'));
    assert_eq!(prompt.chars().nth(70), Some('\u{2026}'));
    assert_eq!(prompt.chars().count(), 140);
    assert!(turn.get("completedAt").is_some());
}

#[tokio::test]
async fn history_rewrite_removes_an_obsolete_preview() {
    use crate::session::domain::RevertState;
    use crate::session::store::SessionStore;
    use serde_json::json;
    let f = RealStorageHandleFixture::new().await;
    let id = f
        .storage
        .create_session(None, None, None, None)
        .await
        .unwrap()
        .public_id;
    stored_turn(&f, &id, "visible", Some("completed"), "previous".into()).await;
    stored_turn(&f, &id, "rewound", Some("completed"), "hidden".into()).await;
    f.storage
        .push_revert_state(
            &id,
            RevertState {
                public_id: "rewind".into(),
                session_id: id.clone(),
                message_id: "rewound".into(),
                snapshot_id: "snap".into(),
                backend_id: "git".into(),
                workspace_root: None,
                restore_failed: false,
                created_at: time::OffsetDateTime::now_utc(),
            },
        )
        .await
        .unwrap();
    let result = call(
        &f,
        LOOKUP,
        json!({"sessionIds": [id], "includeLastTurn": true}),
    )
    .await
    .unwrap();
    assert_eq!(
        result["sessions"][0]["lastTurn"]["promptExcerpt"],
        "previous"
    );
    assert_eq!(
        result["sessions"][0]["lastTurn"]["replyExcerpt"],
        "reply visible"
    );
}

#[tokio::test]
async fn unavailable_owner_leaves_a_title_only_result() {
    use crate::session::store::{RemoteSessionBookmark, SessionStore};
    use serde_json::json;
    let f = RealStorageHandleFixture::new().await;
    let id = uuid::Uuid::now_v7().to_string();
    f.storage
        .save_remote_session_bookmark(&RemoteSessionBookmark {
            session_id: id.clone(),
            node_id: "offline-owner".into(),
            peer_label: "Offline".into(),
            cwd: None,
            created_at: 0,
            title: Some("Saved title".into()),
            fork_origin: None,
        })
        .await
        .unwrap();
    stored_turn(
        &f,
        &id,
        "mirror",
        Some("completed"),
        "must not be shown".into(),
    )
    .await;
    let result = call(
        &f,
        LOOKUP,
        json!({"sessionIds": [id], "includeLastTurn": true}),
    )
    .await
    .unwrap();
    assert_eq!(result["sessions"][0]["title"], "Saved title");
    assert_eq!(
        result["sessions"][0].get("lastTurn"),
        Some(&serde_json::Value::Null)
    );
}

#[tokio::test]
async fn glance_returns_status_even_without_a_completed_turn() {
    use crate::session::{lifecycle::SessionLifecyclePatch, store::SessionStore};
    use serde_json::json;
    let f = RealStorageHandleFixture::new().await;
    let id = f
        .storage
        .create_session(None, None, None, None)
        .await
        .unwrap()
        .public_id;
    f.storage
        .patch_session_lifecycle(
            &id,
            &SessionLifecyclePatch {
                archived: Some(true),
                resolved: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    f.handle.config.event_sink.emit_durable(&id, AgentEventKind::ToolCallStart {
        tool_call_id: "task-list".into(), tool_name: "todowrite".into(),
        arguments: json!({"todos": [{"content": "do not transfer this text", "status": "completed"}, {"content": "next", "status": "in_progress"}]}).to_string(),
    }).await.unwrap();
    let metadata = call(&f, LOOKUP, json!({"sessionIds": [&id]}))
        .await
        .unwrap();
    assert!(metadata["sessions"][0].get("glanceStatus").is_none());
    let unpinned = call(
        &f,
        LOOKUP,
        json!({"sessionIds": [&id], "includeLastTurn": true}),
    )
    .await
    .unwrap();
    assert_eq!(unpinned["sessions"][0]["glanceStatus"]["pinned"], false);
    f.storage.set_session_pinned(&id, true).await.unwrap();
    let response = call(
        &f,
        LOOKUP,
        json!({"sessionIds": [&id], "includeLastTurn": true}),
    )
    .await
    .unwrap();
    assert_eq!(
        response["sessions"][0]["glanceStatus"],
        json!({
            "lifecycle": {"archived": true, "resolved": false},
            "pinned": true,
            "tasks": {"done": 1, "active": 1, "total": 2},
        })
    );
    assert!(response["sessions"][0]["lastTurn"].is_null());
}

#[tokio::test]
async fn preview_unavailable_still_returns_metadata() {
    use crate::session::store::SessionStore;
    use serde_json::json;
    let f = RealStorageHandleFixture::new().await;
    let id = f
        .storage
        .create_session(Some("Still available".into()), None, None, None)
        .await
        .unwrap()
        .public_id;
    stored_turn(
        &f,
        &id,
        "too-large",
        Some("completed"),
        "x".repeat(2 * 1024 * 1024),
    )
    .await;
    let result = call(
        &f,
        LOOKUP,
        json!({"sessionIds": [id], "includeLastTurn": true}),
    )
    .await
    .unwrap();
    assert_eq!(result["sessions"][0]["title"], "Still available");
    assert_eq!(
        result["sessions"][0].get("lastTurn"),
        Some(&serde_json::Value::Null)
    );
}

#[tokio::test]
async fn paging_to_the_start_returns_every_event_once_in_order() {
    let f = RealStorageHandleFixture::new().await;
    let id = session_with_runs(&f, 7).await;
    let window = serde_json::json!({"maxTurns": 2, "maxBytes": 4194304, "truncateBytes": 1024});
    let first = crate::session::load_snapshot::load_session_snapshot_windowed(
        &f.handle,
        f.storage.view_store().unwrap(),
        &id,
        serde_json::from_value(window.clone()).ok(),
    )
    .await
    .unwrap();
    // The load closes orphaned runs, so read the journal after it.
    let total = f
        .storage
        .event_journal()
        .load_session_stream(&id, None, None)
        .await
        .unwrap();
    let mut seqs: Vec<i64> = first.audit.events.iter().map(|e| e.seq).collect();
    let mut before = first.history.unwrap().before;
    let mut pages = 0;
    while let Some(token) = before.take() {
        let page = call(
            &f,
            "querymt/session/history",
            serde_json::json!({"sessionId": id, "before": token, "loadWindow": window}),
        )
        .await
        .unwrap();
        let mut older: Vec<i64> = page["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["seq"].as_i64().unwrap())
            .collect();
        assert!(older.last().unwrap() < seqs.first().unwrap());
        older.extend(seqs);
        seqs = older;
        before = page["history"]["before"].as_str().map(str::to_owned);
        assert_eq!(before.is_none(), page["history"]["complete"] == true);
        pages += 1;
        assert!(pages < 20);
    }
    assert!(pages >= 2);
    assert_eq!(seqs, total.iter().map(|e| e.stream_seq).collect::<Vec<_>>());
}

fn tool_call_cursor_ids(events: &serde_json::Value) -> Vec<String> {
    events
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["kind"]["type"] == "tool_call_end")
        .map(|event| {
            format!(
                "c:{}",
                event["kind"]["data"]["tool_call_id"].as_str().unwrap()
            )
        })
        .collect()
}

#[tokio::test]
async fn older_page_carries_its_cursors() {
    let f = RealStorageHandleFixture::new().await;
    let id = session_with_runs(&f, 7).await;
    let window = serde_json::json!({"maxTurns": 2, "maxBytes": 4194304, "truncateBytes": 1024});
    let first = crate::session::load_snapshot::load_session_snapshot_windowed(
        &f.handle,
        f.storage.view_store().unwrap(),
        &id,
        serde_json::from_value(window.clone()).ok(),
    )
    .await
    .unwrap();
    let held: Vec<String> = first
        .cursor_updates
        .iter()
        .map(|update| update.cursor_id.to_string())
        .collect();
    let token = first.history.unwrap().before.unwrap();
    let page = call(
        &f,
        "querymt/session/history",
        serde_json::json!({"sessionId": id, "before": token, "loadWindow": window}),
    )
    .await
    .unwrap();

    let expected = tool_call_cursor_ids(&page["events"]);
    assert!(!expected.is_empty());
    let got: Vec<String> = page["cursorUpdates"]
        .as_array()
        .expect("the page lists its cursors")
        .iter()
        .map(|update| update["cursorId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(got, expected);
    // The page adds cursors; it does not repeat the ones the load holds.
    assert!(got.iter().all(|cursor| !held.contains(cursor)));
    assert!(page["cursorUpdates"][0].get("sessionUpdate").is_none());
}

#[tokio::test]
async fn undo_invalidates_an_old_history_token() {
    let f = RealStorageHandleFixture::new().await;
    let id = session_with_runs(&f, 5).await;
    let snapshot = crate::session::load_snapshot::load_session_snapshot_windowed(
        &f.handle,
        f.storage.view_store().unwrap(),
        &id,
        Some(crate::session::history_window::LoadWindow {
            max_turns: 1,
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    let token = snapshot.history.unwrap().before.unwrap();
    let params = serde_json::json!({"sessionId": id, "before": token});
    call(&f, "querymt/session/history", params.clone())
        .await
        .unwrap();
    f.storage
        .event_journal()
        .delete_session_events_from(&id, 7)
        .await
        .unwrap();
    let error = call(&f, "querymt/session/history", params)
        .await
        .unwrap_err();
    assert_eq!(error.data.unwrap()["code"], "history_changed");
}

#[tokio::test]
async fn history_and_tool_content_errors_are_typed() {
    let f = RealStorageHandleFixture::new().await;
    let error = call(
        &f,
        "querymt/session/history",
        serde_json::json!({"sessionId": "nope", "before": "0.5"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.data.unwrap()["code"], "session_not_found");
    let id = session_with_runs(&f, 1).await;
    let error = call(
        &f,
        "querymt/session/toolContent",
        serde_json::json!({"sessionId": id, "toolCallId": "missing", "part": "result"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.data.unwrap()["code"], "tool_call_not_found");
    let error = call(
        &f,
        "querymt/session/toolContent",
        serde_json::json!({"sessionId": "nope", "toolCallId": "t0", "part": "result"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.data.unwrap()["code"], "session_not_found");
}

#[tokio::test]
async fn tool_image_returns_the_stored_original() {
    use base64::Engine as _;
    use querymt::chat::{ChatRole, MediaKind, MediaPart, MediaSource, ToolResultPart};
    use querymt_agent_core::model::{AgentMessage, MessagePart};
    use querymt_agent_core::session::store::SessionStore;
    let f = RealStorageHandleFixture::new().await;
    let id = session_with_runs(&f, 1).await;
    let bytes = vec![0x89, b'P', b'N', b'G', 7, 8, 9];
    let media = MediaPart::new(
        MediaKind::Image,
        "image/png".parse().ok(),
        MediaSource::Inline {
            data: bytes.clone(),
        },
    )
    .unwrap();
    let result = |call_id: &str, content| MessagePart::ToolResult {
        call_id: call_id.into(),
        content,
        is_error: false,
        tool_name: Some("read_tool".into()),
        tool_arguments: None,
        compacted_at: None,
    };
    f.storage
        .add_message(
            &id,
            AgentMessage {
                id: "results".into(),
                session_id: id.clone(),
                role: ChatRole::User,
                parts: vec![
                    result("text", vec![ToolResultPart::text("fn main() {}")]),
                    result("img", vec![ToolResultPart::attachment(media)]),
                ],
                created_at: 1,
                parent_message_id: None,
                source_provider: None,
                source_model: None,
            },
        )
        .await
        .unwrap();

    let image = call(
        &f,
        "querymt/session/toolImage",
        serde_json::json!({"sessionId": id, "toolCallId": "img"}),
    )
    .await
    .unwrap();
    assert_eq!(image["mimeType"], "image/png");
    assert_eq!(
        image["data"],
        base64::engine::general_purpose::STANDARD.encode(&bytes)
    );
    let error = call(
        &f,
        "querymt/session/toolImage",
        serde_json::json!({"sessionId": "no-such-session", "toolCallId": "img"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.data.unwrap()["code"], "session_not_found");
    for missing in ["text", "nope"] {
        let error = call(
            &f,
            "querymt/session/toolImage",
            serde_json::json!({"sessionId": id, "toolCallId": missing}),
        )
        .await
        .unwrap_err();
        assert_eq!(error.data.unwrap()["code"], "tool_image_not_found");
    }
}

#[tokio::test]
async fn tool_content_returns_the_complete_result() {
    let f = RealStorageHandleFixture::new().await;
    let id = session_with_runs(&f, 2).await;
    let content = call(
        &f,
        "querymt/session/toolContent",
        serde_json::json!({"sessionId": id, "toolCallId": "t1", "part": "result"}),
    )
    .await
    .unwrap();
    assert_eq!(content["toolCallId"], "t1");
    assert_eq!(
        content["content"].as_str().unwrap().len(),
        "result 1 ".len() + 40 * 1024
    );
}
