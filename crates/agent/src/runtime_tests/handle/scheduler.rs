use super::*;
use crate::session::backend::StorageBackend;
#[cfg(feature = "remote")]
use querymt_agent_mesh::RemoteMeshExt as _;

async fn wait_for_condition<F, Fut>(mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        if f().await {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "condition not met before timeout"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn test_querymt_schedule_ext_create_remote_missing_session_surfaces_error() {
    let f = RemoteScheduleFixture::new(true).await;
    let req = crate::acp::protocol::ExtRequest::new(
        "querymt/schedules/create",
        std::sync::Arc::from(
            serde_json::value::RawValue::from_string(
                serde_json::json!({
                    "node_id": f.node_id,
                    "session_id": f.session_id,
                    "prompt": "daily summary",
                    "trigger": { "type": "interval", "seconds": 300 },
                    "max_runs": 2,
                })
                .to_string(),
            )
            .unwrap(),
        ),
    );

    let err = f
        .client
        .handle
        .ext_method(req)
        .await
        .expect_err("missing persisted remote session should reject schedule create");

    assert_eq!(
        err.code,
        agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND
    );
    assert!(
        err.message.contains("session not found") || err.message.contains("Session not found"),
        "error should mention missing session: {}",
        err.message
    );
    assert!(
        err.message.contains(&f.session_id),
        "error should include session id: {}",
        err.message
    );
    f.finish().await;
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn test_querymt_remote_attach_session_missing_persisted_session_surfaces_error() {
    use crate::agent::remote::RemoteNodeManager;
    use crate::agent::remote::scope::{MeshScopeId, scoped_node_manager_for_peer};
    use kameo::actor::Spawn;

    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let f = RealStorageHandleFixture::new().await;
    f.handle.set_mesh(mesh.clone());

    let remote = RealStorageHandleFixture::new().await;
    let peer_id = *mesh.peer_id();
    let node_id = peer_id.to_string();
    let node_manager = RemoteNodeManager::new(
        remote.handle.config.clone(),
        remote.handle.registry.clone(),
        std::sync::Arc::new(crate::agent::SessionMaterializer::new(
            remote.handle.config.clone(),
        )),
        Some(mesh.clone()),
        remote.handle.ports().schedule_control().cloned(),
    )
    .with_node_name("peer-alpha".to_string());
    let node_manager_ref = RemoteNodeManager::spawn(node_manager);
    crate::agent::remote::test_helpers::fixtures::route_node_manager(mesh, &node_manager_ref);

    let per_peer_name = scoped_node_manager_for_peer(&MeshScopeId::lan_default(), &peer_id);
    mesh.register_actor(node_manager_ref.clone(), per_peer_name)
        .await;
    mesh.inject_known_peer_for_test(peer_id);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let missing_session_id = uuid::Uuid::now_v7().to_string();

    let req = crate::acp::protocol::ExtRequest::new(
        "querymt/remote/attachSession",
        std::sync::Arc::from(
            serde_json::value::RawValue::from_string(
                serde_json::json!({
                    "node_id": node_id,
                    "session_id": missing_session_id,
                })
                .to_string(),
            )
            .unwrap(),
        ),
    );

    let err = f
        .handle
        .ext_method(req)
        .await
        .expect_err("missing persisted remote session should reject attach");

    assert_eq!(
        err.code,
        agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND
    );
    assert!(
        err.message.contains("session not found") || err.message.contains("Session not found"),
        "error should mention missing session: {}",
        err.message
    );
    assert!(
        err.message.contains(&missing_session_id),
        "error should include session id: {}",
        err.message
    );
}

#[tokio::test]
async fn test_querymt_schedule_ext_methods_local() {
    let f = RealStorageHandleFixture::new().await;
    let session = f
        .storage
        .session_store()
        .create_session(None, None, None, None)
        .await
        .expect("create session");
    let session_id = session.public_id;

    let created = ext_method_json(
        &f.handle,
        "querymt/schedules/create",
        serde_json::json!({
            "session_id": session_id,
            "prompt": "daily summary",
            "trigger": { "type": "interval", "seconds": 300 },
            "max_runs": 2,
        }),
    )
    .await;
    let schedule_id = created["schedule"]["public_id"]
        .as_str()
        .expect("schedule id")
        .to_string();

    wait_for_condition(|| {
        let storage = f.storage.clone();
        let session_id = session_id.clone();
        async move {
            storage
                .schedule_repository()
                .expect("schedule repo")
                .list_schedules(&session_id)
                .await
                .map(|s| s.len() == 1)
                .unwrap_or(false)
        }
    })
    .await;

    let listed = ext_method_json(
        &f.handle,
        "querymt/schedules/list",
        serde_json::json!({ "session_id": session_id }),
    )
    .await;
    assert_eq!(listed["schedules"].as_array().map(Vec::len), Some(1));
    assert_eq!(listed["schedules"][0]["public_id"], schedule_id);

    let fetched = ext_method_json(
        &f.handle,
        "querymt/schedules/get",
        serde_json::json!({ "schedule_public_id": schedule_id.clone() }),
    )
    .await;
    assert_eq!(fetched["schedule"]["public_id"], schedule_id);

    let paused = ext_method_json(
        &f.handle,
        "querymt/schedules/pause",
        serde_json::json!({ "schedule_public_id": schedule_id.clone() }),
    )
    .await;
    assert_eq!(paused["action"], "pause");

    wait_for_condition(|| {
        let storage = f.storage.clone();
        let session_id = session_id.clone();
        let schedule_id = schedule_id.clone();
        async move {
            storage
                .schedule_repository()
                .expect("schedule repo")
                .list_schedules(&session_id)
                .await
                .map(|schedules| {
                    schedules.first().is_some_and(|s| {
                        s.public_id == schedule_id && s.state.to_string() == "paused"
                    })
                })
                .unwrap_or(false)
        }
    })
    .await;

    let listed = ext_method_json(
        &f.handle,
        "querymt/schedules/list",
        serde_json::json!({ "session_id": session_id }),
    )
    .await;
    assert_eq!(listed["schedules"][0]["state"], "paused");

    let deleted = ext_method_json(
        &f.handle,
        "querymt/schedules/delete",
        serde_json::json!({ "schedule_public_id": schedule_id.clone() }),
    )
    .await;
    assert_eq!(deleted["action"], "delete");

    let listed = ext_method_json(
        &f.handle,
        "querymt/schedules/list",
        serde_json::json!({ "session_id": session_id }),
    )
    .await;
    assert_eq!(listed["schedules"].as_array().map(Vec::len), Some(0));
}

#[tokio::test]
async fn test_list_schedules_returns_empty_when_scheduler_actor_stops() {
    let f = HandleFixture::new().await;
    assert!(f.schedules.start_scheduler().await);

    if let Some(scheduler) = f.schedules.scheduler() {
        scheduler.shutdown().await;
    }

    let schedules = f
        .schedules
        .list_schedules(None)
        .await
        .expect("list_schedules");
    assert!(schedules.is_empty());
}

#[tokio::test]
async fn test_querymt_schedule_get_missing_returns_not_found() {
    let f = RealStorageHandleFixture::new().await;

    let req = crate::acp::protocol::ExtRequest::new(
        "querymt/schedules/get",
        std::sync::Arc::from(
            serde_json::value::RawValue::from_string(
                serde_json::json!({ "schedule_public_id": "missing-schedule" }).to_string(),
            )
            .unwrap(),
        ),
    );

    let err = f
        .handle
        .ext_method(req)
        .await
        .expect_err("missing schedule should reject get");

    assert_eq!(
        err.code,
        agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND
    );
    assert!(err.message.contains("missing-schedule"));
}

#[tokio::test]
async fn test_get_schedule_returns_none_when_scheduler_actor_stops() {
    let f = HandleFixture::new().await;
    assert!(f.schedules.start_scheduler().await);

    if let Some(scheduler) = f.schedules.scheduler() {
        scheduler.shutdown().await;
    }

    let schedule = f
        .schedules
        .get_schedule("missing-schedule")
        .await
        .expect("get_schedule");
    assert!(schedule.is_none());
}

#[tokio::test]
async fn test_trigger_schedule_now_recovers_from_stopped_scheduler_actor() {
    let f = HandleFixture::new().await;
    assert!(f.schedules.start_scheduler().await);

    if let Some(scheduler) = f.schedules.scheduler() {
        scheduler.shutdown().await;
    }

    // Triggering a missing schedule should still succeed at the transport level
    // once the scheduler is recovered.
    let result = f.schedules.trigger_schedule_now("missing-schedule").await;
    assert!(result.is_ok(), "{result:?}");
}

/// After shutdown, background loops (reconciliation, event subscription) must
/// exit promptly instead of lingering and producing "actor not running" warnings.
///
/// This test verifies the fix for the background task leak: previously,
/// `abort_background_tasks()` only aborted the deadline wake handle but left
/// the reconciliation and event subscription loops running. They would keep
/// trying `tell()` on the dead actor until their next iteration happened to
/// fail, producing noisy WARN-level log messages in the meantime.
#[tokio::test]
async fn test_shutdown_stops_background_loops_promptly() {
    let f = HandleFixture::new().await;
    assert!(f.schedules.start_scheduler().await);

    // Subscribe to events so we can emit one after shutdown
    let _rx = f.handle.subscribe_events();

    // Shut down the scheduler
    if let Some(scheduler) = f.schedules.scheduler() {
        scheduler.shutdown().await;
    }

    // Emit an event that would have been forwarded to the scheduler's
    // event subscription loop. Before the fix, this would cause
    // "failed to send ProcessEvent: actor not running" warnings.
    f.handle
        .emit_event("test-session", crate::events::AgentEventKind::Cancelled);

    // Give the event loop a moment to process (or not, since it should be dead)
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // Drain the broadcast receiver — the event should be there (it was emitted)
    // but the scheduler's background loop should NOT have tried to forward it.
    // We can't directly observe the absence of a log warning in a unit test,
    // but we verify the scheduler actor is truly dead by confirming that
    // metrics() returns the default (the ask fails and returns default).
    if let Some(scheduler) = f.schedules.scheduler() {
        let metrics = scheduler.metrics().await;
        // If the actor is stopped, metrics() returns Default via unwrap_or_default.
        // A fresh default has fires_total == 0, which is fine — the point is
        // the call doesn't hang or panic.
        assert_eq!(metrics.fires_total, 0);
    }

    // The real assertion: we can immediately start a new scheduler without
    // the old background loops interfering with lease acquisition.
    f.schedules.clear_scheduler_handle();
    assert!(
        f.schedules.start_scheduler().await,
        "new scheduler must acquire lease immediately after shutdown — \
         old background loops must not interfere"
    );
}

/// After shutdown, the lease is released and a new scheduler can acquire it
/// without waiting for TTL expiry.
///
/// Before the fix, the lease renewal loop could still be running after the
/// actor was stopped and might re-acquire or interfere with the lease between
/// the release and the new scheduler's acquisition attempt.
#[tokio::test]
async fn test_shutdown_releases_lease_for_immediate_reacquisition() {
    let f = HandleFixture::new().await;

    // Start and stop the scheduler twice in quick succession.
    // If background loops leak, the second start would fail because the
    // first scheduler's renewal loop would still hold (or contest) the lease.
    for i in 0..3 {
        assert!(
            f.schedules.start_scheduler().await,
            "scheduler start #{} should acquire lease",
            i + 1
        );

        if let Some(scheduler) = f.schedules.scheduler() {
            scheduler.shutdown().await;
        }
        f.schedules.clear_scheduler_handle();

        // No sleep between iterations — the old loops must already be dead
    }

    // Final start should also work
    assert!(
        f.schedules.start_scheduler().await,
        "final scheduler start should acquire lease after rapid stop/start cycles"
    );
}

/// The scheduler extension provides `ScheduleControl`; the port starts the
/// scheduler on first use, so its caller holds none (task 3.10).
#[tokio::test]
async fn schedule_control_is_provided_by_the_scheduler_extension() {
    let f = HandleFixture::new().await;
    let control = f
        .handle
        .ports()
        .schedule_control()
        .expect("the scheduler extension provides the port")
        .clone();
    assert!(f.schedules.scheduler().is_none());
    assert!(control.available().await);
    assert!(f.schedules.scheduler().is_some());
    assert!(control.list(None).await.unwrap().is_empty());
    // A change to a schedule nobody stored is the scheduler's own no-op.
    control.pause(None, "no-such-schedule").await.unwrap();
}

/// Design D2: after the scheduler extension stopped, its port answers at
/// once and starts no scheduler: a lookup finds nothing and a call is
/// refused, and the lease stays free for another runtime.
#[tokio::test]
async fn schedule_control_after_stop_refuses_without_starting_a_scheduler() {
    use querymt_agent_runtime::extension::{Extension, WeakAgentRuntime};

    let f = HandleFixture::new().await;
    let control = f
        .handle
        .ports()
        .schedule_control()
        .expect("the scheduler extension provides the port")
        .clone();
    f.schedules.start(&WeakAgentRuntime::new()).await.unwrap();
    assert!(f.schedules.scheduler().is_some());
    f.schedules.stop().await.unwrap();
    assert!(f.schedules.scheduler().is_none());

    let asked = std::time::Instant::now();
    assert!(!control.available().await);
    assert!(control.list(None).await.unwrap().is_empty());
    let refused = control.pause(None, "no-such-schedule").await.unwrap_err();
    assert!(refused.to_string().contains("scheduler unavailable"));
    assert!(!f.schedules.start_scheduler().await);
    assert!(
        f.schedules.scheduler().is_none(),
        "no scheduler was started after stop"
    );
    assert!(asked.elapsed() < std::time::Duration::from_secs(1));
}

/// Covers agent-extensions / Scheduler lease held by another process: the
/// runtime starts without a scheduler, and the schedule methods answer as
/// they did before the scheduler was an extension.
#[tokio::test]
async fn scheduler_lease_held_by_another_process() {
    let f = HandleFixture::new().await;
    let repo = f
        .handle
        .config
        .storage
        .schedule_repository()
        .expect("the test storage has a schedule repository");
    assert!(
        repo.try_acquire_scheduler_lease("another-process", 600)
            .await
            .unwrap()
    );

    assert!(!f.schedules.start_scheduler().await);
    assert!(f.schedules.scheduler().is_none());

    // Listing answers an empty list: no scheduler means no schedules.
    let listed = ext_method_json(&f.handle, "querymt/schedules/list", serde_json::json!({})).await;
    assert_eq!(listed["schedules"], serde_json::json!([]));
    // A schedule cannot be created without a scheduler.
    let params = serde_json::value::RawValue::from_string(
        serde_json::json!({
            "session_id": "no-such-session",
            "prompt": "p",
            "trigger": {"type": "interval", "seconds": 60},
        })
        .to_string(),
    )
    .unwrap();
    use crate::send_agent::SendAgent;
    let error = f
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/schedules/create",
            std::sync::Arc::from(params),
        ))
        .await
        .expect_err("no session, no scheduler");
    assert_ne!(
        error.code,
        crate::acp::protocol::Error::method_not_found().code
    );
}

/// The invalid-params answer of the seven schedule methods is the one their
/// handlers gave before they had typed `Params`: invalid-params with
/// `{"error": <serde message>}` (task 3.2, kept by 3.11).
#[tokio::test]
async fn schedule_methods_keep_their_invalid_params_answer() {
    use crate::send_agent::SendAgent;
    let f = HandleFixture::new().await;
    for (method, name) in [
        ("querymt/schedules/create", "CreateScheduleControlRequest"),
        ("querymt/schedules/list", "ListSchedulesControlRequest"),
        ("querymt/schedules/get", "GetScheduleControlRequest"),
        ("querymt/schedules/pause", "ScheduleActionControlRequest"),
        ("querymt/schedules/resume", "ScheduleActionControlRequest"),
        ("querymt/schedules/trigger", "ScheduleActionControlRequest"),
        ("querymt/schedules/delete", "ScheduleActionControlRequest"),
    ] {
        let params = serde_json::value::RawValue::from_string("5".into()).unwrap();
        let error = f
            .handle
            .ext_method(crate::acp::protocol::ExtRequest::new(
                method,
                std::sync::Arc::from(params),
            ))
            .await
            .expect_err(method);
        assert_eq!(
            error.code,
            crate::acp::protocol::Error::invalid_params().code,
            "{method}"
        );
        let data = error.data.as_ref().expect(method);
        assert_eq!(
            data["error"],
            format!("invalid type: integer `5`, expected struct {name} at line 1 column 1"),
            "{method}"
        );
        assert_eq!(data.as_object().unwrap().len(), 1, "{method}: {data}");
    }
}

/// What the scheduler extension adds to the capabilities report, which the
/// kernel's own golden test no longer holds (task 3.11).
#[tokio::test]
async fn capabilities_list_the_scheduler() {
    let f = HandleFixture::new().await;
    let methods = f.handle.listed_extension_methods();
    for name in [
        "querymt/schedules/create",
        "querymt/schedules/list",
        "querymt/schedules/get",
        "querymt/schedules/pause",
        "querymt/schedules/resume",
        "querymt/schedules/trigger",
        "querymt/schedules/delete",
    ] {
        assert!(methods.contains(&name), "{name} is listed");
    }
    assert!(
        f.handle
            .listed_extension_notifications()
            .contains(&"querymt/schedules/changed")
    );
    assert!(f.handle.extension_report().features.schedules);
}
