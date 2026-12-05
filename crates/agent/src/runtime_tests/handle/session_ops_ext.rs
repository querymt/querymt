use super::*;

#[tokio::test]
async fn querymt_session_discard_queued_input_is_idempotent_when_not_pending() {
    let f = HandleFixture::new().await;
    let session = f
        .handle
        .config
        .provider
        .history_store()
        .create_session(None, None, None, None)
        .await
        .expect("create session");
    register_test_session(&f, &session.public_id).await;

    let result = ext_method_json(
        &f.handle,
        "querymt/session/discardQueuedInput",
        serde_json::json!({
            "session_id": session.public_id,
            "input_id": "missing-input"
        }),
    )
    .await;

    assert_eq!(result["status"], "not_pending");
    assert_eq!(result["data"]["input_id"], "missing-input");
}

#[tokio::test]
async fn querymt_session_undo_stack_returns_empty_stack_for_new_session() {
    let f = HandleFixture::new().await;

    let result = ext_method_json(
        &f.handle,
        "querymt/session/undoStack",
        serde_json::json!({ "session_id": "test-session" }),
    )
    .await;

    assert_eq!(result["undo_stack"].as_array().map(Vec::len), Some(0));
}

#[tokio::test]
async fn querymt_session_undo_stack_reports_which_frames_failed() {
    let f = HandleFixture::new().await;
    let store = f.handle.config.provider.history_store();
    let session = store
        .create_session(None, None, None, None)
        .await
        .expect("create session");
    register_test_session(&f, &session.public_id).await;
    for (id, message_id, restore_failed) in [("rev-1", "msg-1", false), ("rev-2", "msg-2", true)] {
        store
            .push_revert_state(
                &session.public_id,
                crate::session::domain::RevertState {
                    public_id: id.to_string(),
                    session_id: session.public_id.clone(),
                    message_id: message_id.to_string(),
                    snapshot_id: "snap".into(),
                    backend_id: "git".to_string(),
                    workspace_root: None,
                    restore_failed,
                    created_at: time::OffsetDateTime::now_utc(),
                },
            )
            .await
            .expect("push revert state");
    }

    let result = ext_method_json(
        &f.handle,
        "querymt/session/undoStack",
        serde_json::json!({ "session_id": session.public_id }),
    )
    .await;

    assert_eq!(
        result["undo_stack"],
        serde_json::json!([
            { "message_id": "msg-1", "restore_failed": false },
            { "message_id": "msg-2", "restore_failed": true },
        ])
    );
}

#[tokio::test]
async fn querymt_session_undo_stack_rejects_missing_session_id() {
    let f = HandleFixture::new().await;
    let req = crate::acp::protocol::ExtRequest::new("querymt/session/undoStack", raw_params("{}"));

    let err = f
        .handle
        .ext_method(req)
        .await
        .expect_err("missing session_id should be invalid params");

    assert_eq!(err.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn querymt_session_undo_routes_profile_bound_session_to_profile_runtime() {
    let (f, _profile_dir) = profile_fixture_with_files(&[("alpha.toml", ALPHA_PROFILE_TOML)]).await;
    register_bound_test_session(&f, "session-1", "alpha").await;

    let result = ext_method_json(
        &f.handle,
        "querymt/session/undo",
        serde_json::json!({ "session_id": "session-1", "message_id": "msg-1" }),
    )
    .await;

    assert_eq!(result["success"], false);
    assert!(
        !result["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Session not found"),
        "profile-bound session should route to profile runtime: {result:?}"
    );
}

#[tokio::test]
async fn querymt_session_redo_routes_profile_bound_session_to_profile_runtime() {
    let (f, _profile_dir) = profile_fixture_with_files(&[("alpha.toml", ALPHA_PROFILE_TOML)]).await;
    register_bound_test_session(&f, "session-1", "alpha").await;

    let result = ext_method_json(
        &f.handle,
        "querymt/session/redo",
        serde_json::json!({ "session_id": "session-1" }),
    )
    .await;

    assert_eq!(result["success"], false);
    assert!(
        !result["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Session not found"),
        "profile-bound session should route to profile runtime: {result:?}"
    );
}

#[tokio::test]
async fn title_actions_route_profile_bound_session_to_profile_runtime() {
    const TITLED_ALPHA_PROFILE_TOML: &str = r#"
[agent]
provider = "test"
model = "test-model"
system = "alpha"

[agent.session_title]
provider = "test"
model = "title-model"
automatic = false
"#;
    let profile_dir = tempfile::tempdir().expect("profile dir");
    write_profile(profile_dir.path(), "alpha.toml", TITLED_ALPHA_PROFILE_TOML);
    let f = HandleFixture::new().await;
    // Profile runtimes share the front runtime's storage, as `AgentInfra` does in production.
    let storage = f.handle.config.storage.clone();
    let f = f
        .with_profile_storage("alpha", profile_dir.path(), storage)
        .await;
    let store = f.handle.config.provider.history_store();
    let bound = store
        .create_session(None, None, None, None)
        .await
        .expect("create bound session")
        .public_id;
    let unbound = store
        .create_session(None, None, None, None)
        .await
        .expect("create unbound session")
        .public_id;
    bind_test_profile(&f, &bound, "alpha").await;

    let regenerate = |id: String| {
        let handle = &f.handle;
        async move {
            handle
                .ext_method(crate::acp::protocol::ExtRequest::new(
                    "querymt/session/regenerateTitle",
                    raw_params(&serde_json::json!({ "sessionId": id }).to_string()),
                ))
                .await
                .expect_err("a session without conversation text cannot be titled")
        }
    };
    // The front runtime has no title service; the bound profile has one, so its
    // session reaches title generation (and finds no conversation text).
    assert_eq!(
        regenerate(unbound).await.data.unwrap()["code"],
        "title_generation_disabled"
    );
    assert_eq!(
        regenerate(bound.clone()).await.data.unwrap()["code"],
        "title_no_context"
    );

    let saved = ext_method_json(
        &f.handle,
        "querymt/session/setTitle",
        serde_json::json!({ "sessionId": bound, "title": "Profile title" }),
    )
    .await;
    assert_eq!(saved["title"], "Profile title");
    assert_eq!(
        store
            .get_session_title_state(&bound)
            .await
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Profile title")
    );
}

/// An unknown session is reported like every other session operation:
/// `-32602` with error data `code` `session_not_found`.
async fn assert_unknown_session_error(f: &HandleFixture, method: &str, params: serde_json::Value) {
    let error = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            method,
            raw_params(&params.to_string()),
        ))
        .await
        .expect_err("an unknown session is refused");
    assert_eq!(
        error.code,
        agent_client_protocol::ErrorCode::INVALID_PARAMS,
        "{method}: {error:?}"
    );
    assert_eq!(
        error
            .data
            .as_ref()
            .and_then(|data| data.get("code"))
            .and_then(serde_json::Value::as_str),
        Some("session_not_found"),
        "{method}: {error:?}"
    );
}

#[tokio::test]
async fn querymt_session_undo_unknown_session_is_session_not_found() {
    let f = HandleFixture::new().await;
    assert_unknown_session_error(
        &f,
        "querymt/session/undo",
        serde_json::json!({ "session_id": "missing", "message_id": "msg-1" }),
    )
    .await;
}

#[tokio::test]
async fn querymt_session_redo_unknown_session_is_session_not_found() {
    let f = HandleFixture::new().await;
    assert_unknown_session_error(
        &f,
        "querymt/session/redo",
        serde_json::json!({ "session_id": "missing" }),
    )
    .await;
}

#[tokio::test]
async fn querymt_session_lifecycle_ext_reads_and_patches_without_loading() {
    let f = HandleFixture::new().await;
    let store = f.handle.config.provider.history_store();
    let session = store
        .create_session(None, None, None, None)
        .await
        .expect("create stored session");
    let session_id = session.public_id;

    let initial = ext_method_json(
        &f.handle,
        "querymt/session/getLifecycle",
        serde_json::json!({ "session_id": session_id }),
    )
    .await;
    assert_eq!(initial["resolved"], false);
    assert_eq!(initial["archived"], false);
    assert!(initial["resolved_at"].is_null());
    assert!(f.handle.registry.lock().await.get(&session_id).is_none());

    let updated = ext_method_json(
        &f.handle,
        "querymt/session/setLifecycle",
        serde_json::json!({
            "session_id": session_id,
            "resolved": true,
            "archived": true
        }),
    )
    .await;
    assert_eq!(updated["resolved"], true);
    assert_eq!(updated["archived"], true);
    assert!(updated["resolved_at"].is_string());
    assert!(updated["archived_at"].is_string());

    let restored = ext_method_json(
        &f.handle,
        "querymt/session/setLifecycle",
        serde_json::json!({ "session_id": session_id, "archived": false }),
    )
    .await;
    assert_eq!(restored["resolved"], true);
    assert_eq!(restored["archived"], false);
    assert!(restored["archived_at"].is_null());
    assert!(f.handle.registry.lock().await.get(&session_id).is_none());
}

#[tokio::test]
async fn querymt_session_lifecycle_ext_rejects_empty_and_null_patches() {
    let f = HandleFixture::new().await;
    let missing = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/session/setLifecycle",
            raw_params(&serde_json::json!({ "session_id": "missing" }).to_string()),
        ))
        .await
        .expect_err("empty patch is invalid");
    assert_eq!(
        missing.code,
        agent_client_protocol::ErrorCode::INVALID_PARAMS
    );

    let null_value = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/session/setLifecycle",
            raw_params(
                &serde_json::json!({
                    "session_id": "missing",
                    "resolved": null
                })
                .to_string(),
            ),
        ))
        .await
        .expect_err("null desired state is invalid");
    assert_eq!(
        null_value.code,
        agent_client_protocol::ErrorCode::INVALID_PARAMS
    );
}

#[tokio::test]
async fn reconcile_on_stop_of_unloaded_session_closes_orphaned_run() {
    use crate::session::projection::EventJournal;
    let f = RealStorageHandleFixture::new().await;
    let session_id = f
        .storage
        .create_session(None, None, None, None)
        .await
        .expect("create local session")
        .public_id;
    crate::session::run_reconcile::tests::seed(
        &f.storage,
        &session_id,
        crate::session::run_reconcile::tests::started("orphan"),
    )
    .await;

    // The session is not in the registry, so Stop must reconcile directly.
    f.handle
        .stop_session_in_runtime(&session_id)
        .await
        .expect("stop unloaded session");

    let interrupted = f
        .storage
        .load_session_stream(&session_id, None, None)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| {
            matches!(&e.kind, crate::events::AgentEventKind::RunCompleted { run_id, outcome, .. }
                if run_id == "orphan" && outcome == "interrupted")
        })
        .count();
    assert_eq!(interrupted, 1);
}

#[tokio::test]
async fn stop_of_idle_loaded_session_returns_without_full_grace_wait() {
    let f = HandleFixture::new().await;
    let session = f
        .handle
        .config
        .provider
        .history_store()
        .create_session(None, None, None, None)
        .await
        .expect("create session");
    register_test_session(&f, &session.public_id).await;

    let started = std::time::Instant::now();
    f.handle
        .stop_session_in_runtime(&session.public_id)
        .await
        .expect("stop idle session");

    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "stop took {:?}",
        started.elapsed()
    );
    assert!(
        f.handle
            .registry
            .lock()
            .await
            .get(&session.public_id)
            .is_none()
    );
}

#[tokio::test]
async fn terminate_session_removes_and_shuts_down_the_actor() {
    let f = HandleFixture::new().await;
    let session = f
        .handle
        .config
        .provider
        .history_store()
        .create_session(None, None, None, None)
        .await
        .expect("create session");
    register_test_session(&f, &session.public_id).await;
    let session_ref = f
        .handle
        .registry
        .lock()
        .await
        .get(&session.public_id)
        .cloned()
        .expect("registered");

    let guard = f.handle.terminate_for_delete(&session.public_id).await;

    assert!(
        f.handle
            .registry
            .lock()
            .await
            .get(&session.public_id)
            .is_none()
    );
    assert!(session_ref.get_runtime_status().await.is_err());
    drop(guard);
    // Unloaded sessions are a no-op.
    drop(f.handle.terminate_for_delete(&session.public_id).await);
}

#[tokio::test]
async fn delete_guard_blocks_only_load_of_the_same_session() {
    use std::time::Duration;
    let f = RealStorageHandleFixture::new().await;
    let doomed = seed_session_with_reasoning(&f, None).await;
    let other = seed_session_with_reasoning(&f, None).await;
    let load = |id: &str| {
        crate::acp::protocol::LoadSessionRequest::new(
            SessionId::from(id.to_string()),
            std::path::PathBuf::new(),
        )
    };

    async fn step<T>(label: &str, fut: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(std::time::Duration::from_secs(20), fut)
            .await
            .unwrap_or_else(|_| panic!("step timed out: {label}"))
    }

    // An empty directory: a session cwd makes the actor index its workspace in
    // the background, and indexing a large tree (e.g. the system temp dir)
    // would stall runtime shutdown at the end of the test.
    let new_session_cwd = tempfile::tempdir().expect("tempdir");

    let guard = step(
        "terminate_for_delete",
        f.handle.terminate_for_delete(&doomed),
    )
    .await;

    // A load of the session being deleted waits for the guard.
    assert!(
        tokio::time::timeout(
            Duration::from_millis(300),
            f.handle.load_session(load(&doomed))
        )
        .await
        .is_err(),
        "load of a session under deletion must wait"
    );

    // Creating sessions and loading other sessions are not held up.
    step(
        "new_session while delete guard held",
        f.handle
            .new_session(NewSessionRequest::new(new_session_cwd.path().to_path_buf())),
    )
    .await
    .expect("new_session");
    step(
        "load other session while delete guard held",
        f.handle.load_session(load(&other)),
    )
    .await
    .expect("load other");

    // Once the row is gone and the guard is released, the load fails cleanly
    // and no actor is registered for the deleted session.
    step(
        "delete row",
        f.handle
            .config
            .provider
            .history_store()
            .delete_session(&doomed),
    )
    .await
    .expect("delete row");
    drop(guard);
    assert!(
        step("final load", f.handle.load_session(load(&doomed)))
            .await
            .is_err()
    );
    assert!(
        step("registry lock", f.handle.registry.lock())
            .await
            .get(&doomed)
            .is_none()
    );
}

#[tokio::test]
async fn run_lease_file_removed_on_delete_only_when_free() {
    let f = RealStorageHandleFixture::new().await;
    let root = crate::session::run_lease::RunLeaseRoot::new(
        f.storage.run_lease_root().expect("lease root"),
    );
    let mut ids = Vec::new();
    for _ in 0..2 {
        ids.push(
            f.storage
                .create_session(None, None, None, None)
                .await
                .expect("create local session")
                .public_id,
        );
    }
    // Free session: a lease file exists from an earlier run.
    drop(root.try_acquire(&ids[0]).unwrap().unwrap());
    // Busy session: the lease is held while it is deleted.
    let held = root.try_acquire(&ids[1]).unwrap().unwrap();

    for id in &ids {
        SendAgent::delete_session(
            &f.handle,
            DeleteSessionRequest::new(SessionId::from(id.clone())),
        )
        .await
        .expect("delete session");
    }

    assert!(!root.lease_path(&ids[0]).unwrap().exists());
    assert!(root.lease_path(&ids[1]).unwrap().exists());
    drop(held);
}

#[tokio::test]
async fn querymt_session_set_pinned_notifies_only_when_state_changes() {
    let f = RealStorageHandleFixture::new().await;
    let session = f
        .storage
        .create_session(None, None, None, None)
        .await
        .expect("create local session");
    let session_id = session.public_id;
    let mut ext_notifications = f.handle.subscribe_ext_notifications();
    let (bridge_tx, mut bridge_rx) = tokio::sync::mpsc::channel(8);
    f.handle
        .set_bridge(crate::acp::client_bridge::ClientBridgeSender::new(
            bridge_tx,
        ))
        .await;

    let pinned = ext_method_json(
        &f.handle,
        "querymt/session/setPinned",
        serde_json::json!({ "session_id": session_id, "pinned": true }),
    )
    .await;
    assert_eq!(pinned["session_id"], session_id);
    assert_eq!(pinned["pinned"], true);
    assert!(pinned["pinned_at"].as_str().is_some());
    let timestamp = pinned["pinned_at"].clone();

    let global = ext_notifications.recv().await.expect("global notification");
    assert_eq!(
        global.method.as_ref(),
        crate::acp::shared::QMT_NOTIFICATION_SESSION_PINS_CHANGED
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(global.params.get()).unwrap()["session_id"],
        session_id
    );
    match bridge_rx.recv().await.expect("stdio bridge notification") {
        crate::acp::client_bridge::ClientBridgeMessage::ExtNotification(notification) => {
            assert_eq!(
                notification.method.as_ref(),
                crate::acp::shared::QMT_NOTIFICATION_SESSION_PINS_CHANGED
            );
        }
        other => panic!("expected extension notification, got {other:?}"),
    }

    let repeated = ext_method_json(
        &f.handle,
        "querymt/session/setPinned",
        serde_json::json!({ "session_id": session_id, "pinned": true }),
    )
    .await;
    assert_eq!(repeated["pinned_at"], timestamp);
    assert!(matches!(
        ext_notifications.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    assert!(matches!(
        bridge_rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));

    for params in [
        serde_json::json!({ "session_id": session_id }),
        serde_json::json!({ "session_id": session_id, "pinned": null }),
        serde_json::json!({ "session_id": session_id, "pinned": "true" }),
    ] {
        let error = f
            .handle
            .ext_method(crate::acp::protocol::ExtRequest::new(
                "querymt/session/setPinned",
                raw_params(&params.to_string()),
            ))
            .await
            .expect_err("invalid pinned state must be rejected");
        assert_eq!(error.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
    }
    let missing = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/session/setPinned",
            raw_params(&serde_json::json!({ "session_id": "missing", "pinned": true }).to_string()),
        ))
        .await
        .expect_err("missing local session must be rejected");
    assert_eq!(
        missing.code,
        agent_client_protocol::ErrorCode::INVALID_PARAMS
    );
    assert!(matches!(
        ext_notifications.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));

    let unpinned = ext_method_json(
        &f.handle,
        "querymt/session/setPinned",
        serde_json::json!({ "session_id": session_id, "pinned": false }),
    )
    .await;
    assert_eq!(unpinned["pinned"], false);
    assert!(unpinned["pinned_at"].is_null());
    let changed = ext_notifications.recv().await.expect("unpin invalidation");
    assert_eq!(
        changed.method.as_ref(),
        crate::acp::shared::QMT_NOTIFICATION_SESSION_PINS_CHANGED
    );
    let _ = bridge_rx.recv().await.expect("stdio unpin notification");

    ext_method_json(
        &f.handle,
        "querymt/session/setPinned",
        serde_json::json!({ "session_id": session_id, "pinned": true }),
    )
    .await;
    let _ = ext_notifications.recv().await.expect("repin invalidation");
    let _ = bridge_rx.recv().await.expect("stdio repin notification");
    crate::send_agent::SendAgent::delete_session(
        &f.handle,
        crate::acp::protocol::DeleteSessionRequest::new(crate::acp::protocol::SessionId::from(
            session_id,
        )),
    )
    .await
    .expect("delete pinned local session");
    let deleted = ext_notifications.recv().await.expect("delete invalidation");
    assert_eq!(
        deleted.method.as_ref(),
        crate::acp::shared::QMT_NOTIFICATION_SESSION_PINS_CHANGED
    );
    let _ = bridge_rx.recv().await.expect("stdio delete notification");
}

#[tokio::test]
async fn acp_pinned_filter_composes_before_paging_and_hydrates_local_pin_metadata() {
    let f = RealStorageHandleFixture::new().await;
    let cwd = std::path::PathBuf::from("/tmp/querymt-pinned-filter");
    let store = &f.storage;
    let oldest = store
        .create_session(None, Some(cwd.clone()), None, None)
        .await
        .expect("create oldest root");
    for _ in 0..10 {
        store
            .create_session(None, Some(cwd.clone()), None, None)
            .await
            .expect("create unpinned root");
    }
    let newest_pin = store
        .create_session(None, Some(cwd.clone()), None, None)
        .await
        .expect("create matching root pin");
    let child_pin = store
        .create_session(
            None,
            Some(cwd.clone()),
            Some(oldest.public_id.clone()),
            Some(crate::session::domain::ForkOrigin::User),
        )
        .await
        .expect("create child pin");
    let other_cwd_pin = store
        .create_session(None, Some("/tmp/querymt-other".into()), None, None)
        .await
        .expect("create other workspace pin");
    let lifecycle = crate::session::lifecycle::SessionLifecyclePatch {
        resolved: Some(true),
        archived: Some(true),
    };
    for session_id in [
        oldest.public_id.as_str(),
        newest_pin.public_id.as_str(),
        child_pin.public_id.as_str(),
        other_cwd_pin.public_id.as_str(),
    ] {
        store
            .patch_session_lifecycle(session_id, &lifecycle)
            .await
            .expect("set lifecycle");
        store
            .set_session_pinned(session_id, true)
            .await
            .expect("pin session");
    }
    {
        let conn = f.storage.conn_for_test();
        conn.lock()
            .execute(
                "UPDATE sessions SET updated_at = '2000-01-01T00:00:00Z' WHERE public_id = ?1",
                rusqlite::params![oldest.public_id],
            )
            .unwrap();
    }

    let make_request = |meta| {
        crate::acp::protocol::ListSessionsRequest::new()
            .cwd(cwd.clone())
            .meta(meta)
    };
    let mut root_meta = crate::acp::protocol::Meta::new();
    root_meta.insert("session_scope".into(), serde_json::json!("root"));
    let activity_page = crate::api::AgentSessions::list_for_acp_with_runtime(
        &f.handle,
        f.storage.view_store().expect("view store"),
        make_request(root_meta),
    )
    .await
    .expect("unfiltered activity page");
    assert_eq!(activity_page.total_count, 12);
    assert_eq!(activity_page.sessions.len(), 10);
    assert!(activity_page.next_cursor.is_some());
    assert!(
        !activity_page
            .sessions
            .iter()
            .any(|info| info.session_id.to_string() == oldest.public_id)
    );

    let mut pinned_meta = crate::acp::protocol::Meta::new();
    pinned_meta.insert("session_scope".into(), serde_json::json!("root"));
    pinned_meta.insert(
        "querymt".into(),
        serde_json::json!({
            "sessionFilters": {
                "pinned": true,
                "resolution": "resolved",
                "archive": "only"
            }
        }),
    );
    let pinned_page = crate::api::AgentSessions::list_for_acp_with_runtime(
        &f.handle,
        f.storage.view_store().expect("view store"),
        make_request(pinned_meta.clone()),
    )
    .await
    .expect("filtered pinned page");
    assert_eq!(pinned_page.total_count, 2);
    assert_eq!(pinned_page.sessions.len(), 2);
    assert!(pinned_page.next_cursor.is_none());
    assert_eq!(
        pinned_page.sessions[0].session_id.to_string(),
        newest_pin.public_id
    );
    assert_eq!(
        pinned_page.sessions[1].session_id.to_string(),
        oldest.public_id
    );
    for info in &pinned_page.sessions {
        let querymt = info.meta.as_ref().unwrap().get("querymt").unwrap();
        assert_eq!(querymt["pin"]["pinned"], true);
        assert_eq!(querymt["pin"].as_object().unwrap().len(), 2);
        assert!(querymt["pin"]["pinned_at"].as_str().is_some());
        assert_eq!(querymt["lifecycle"]["resolved"], true);
        assert_eq!(querymt["lifecycle"]["archived"], true);
    }

    let mut unpinned_meta = crate::acp::protocol::Meta::new();
    unpinned_meta.insert("session_scope".into(), serde_json::json!("root"));
    unpinned_meta.insert(
        "querymt".into(),
        serde_json::json!({ "sessionFilters": { "pinned": false } }),
    );
    let unpinned_page = crate::api::AgentSessions::list_for_acp_with_runtime(
        &f.handle,
        f.storage.view_store().expect("view store"),
        make_request(unpinned_meta),
    )
    .await
    .expect("filtered unpinned page");
    assert_eq!(unpinned_page.total_count, 10);
    assert!(unpinned_page.sessions.iter().all(|info| {
        let querymt = info.meta.as_ref().and_then(|meta| meta.get("querymt"));
        querymt.is_some_and(|value| {
            value["pin"]["pinned"] == false && value["pin"]["pinned_at"].is_null()
        })
    }));

    for pinned in [serde_json::Value::Null, serde_json::json!("true")] {
        let mut invalid_meta = crate::acp::protocol::Meta::new();
        invalid_meta.insert(
            "querymt".into(),
            serde_json::json!({ "sessionFilters": { "pinned": pinned } }),
        );
        assert!(
            crate::api::AgentSessions::list_for_acp_with_runtime(
                &f.handle,
                f.storage.view_store().expect("view store"),
                make_request(invalid_meta),
            )
            .await
            .is_err()
        );
    }

    #[cfg(feature = "remote")]
    {
        pinned_meta.insert("remoteNodeIds".into(), serde_json::json!(["remote-node"]));
        let error = crate::api::AgentSessions::list_for_acp_with_runtime(
            &f.handle,
            f.storage.view_store().expect("view store"),
            make_request(pinned_meta),
        )
        .await
        .expect_err("pin filtering with remote nodes must be rejected");
        assert!(
            error
                .to_string()
                .contains("cannot be combined with remoteNodeIds")
        );
    }
}
