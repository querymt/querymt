//! Session operations that recover across an actor replacement on another
//! node. They run on the test mesh, so they live with the mesh extension.

use crate::handle::remote_mesh::RemoteMeshExt as _;
use crate::handle::remote_sessions::RemoteSessionsExt as _;
use querymt_agent_runtime::agent::core::SessionRuntime;
use querymt_agent_runtime::agent::handle::session_operation::fixtures::{
    bookmark, failure, handle_with_real_storage_and,
};

async fn handle_with_real_storage() -> (
    querymt_agent_runtime::AgentRuntime,
    std::sync::Arc<querymt_agent_runtime::session::sqlite_storage::SqliteStorage>,
    tempfile::TempDir,
) {
    handle_with_real_storage_and(crate::extension::factories()).await
}
use crate::test_helpers::SessionActorMeshExt as _;
use kameo::actor::Spawn;
use querymt_agent_runtime::agent::handle::session_operation::{
    SessionOperation, SessionOperationError,
};
use querymt_agent_runtime::agent::session_actor::SessionActor;
use querymt_agent_runtime::error::AgentError;
use querymt_agent_runtime::session::backend::StorageBackend;
use querymt_remote::{DeliveryCertainty, RemoteTransportFailureKind};
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_recovery_retries_idempotent_operation_after_actor_replacement() {
    assert_actor_replacement_retry(
        SessionOperation::DiscardQueuedInput,
        DeliveryCertainty::Unknown,
        true,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_recovery_retries_not_delivered_operation_after_actor_replacement() {
    assert_actor_replacement_retry(
        SessionOperation::LegacyPrompt,
        DeliveryCertainty::NotDelivered,
        true,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_recovery_does_not_replay_ambiguous_input_after_actor_replacement() {
    assert_actor_replacement_retry(
        SessionOperation::SubmitInput { has_key: true },
        DeliveryCertainty::Unknown,
        false,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_recovery_repeated_actor_replacements_do_not_stall_idle_mesh() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        for _ in 0..3 {
            assert_actor_replacement_retry(
                SessionOperation::DiscardQueuedInput,
                DeliveryCertainty::Unknown,
                true,
            )
            .await;
            assert_actor_replacement_retry(
                SessionOperation::LegacyPrompt,
                DeliveryCertainty::NotDelivered,
                true,
            )
            .await;
            assert_actor_replacement_retry(
                SessionOperation::SubmitInput { has_key: true },
                DeliveryCertainty::Unknown,
                false,
            )
            .await;
        }
    })
    .await
    .expect("repeated replacements must not require network activity to wake the mesh");
}

async fn assert_actor_replacement_retry(
    operation: SessionOperation,
    certainty: DeliveryCertainty,
    should_retry: bool,
) {
    let mesh = crate::test_helpers::fixtures::get_test_mesh().await.clone();
    let (handle, _storage, _tmp) = handle_with_real_storage().await;
    let handle = Arc::new(handle);
    let (host, _host_storage, _host_tmp) = handle_with_real_storage().await;
    handle.set_mesh(mesh.clone());
    let id = format!("operation-replacement-{}", uuid::Uuid::now_v7());
    let make_actor = || {
        SessionActor::spawn(
            SessionActor::new(
                host.config.clone(),
                id.clone(),
                SessionRuntime::new(
                    None,
                    Default::default(),
                    querymt_agent_runtime::agent::core::McpToolState::empty(),
                ),
            )
            .with_mesh(Some(mesh.clone())),
        )
    };
    let original = make_actor();
    let replacement = make_actor();
    // Each actor is served through a gateway with its routes on the mesh.
    original.wait_for_startup().await;
    replacement.wait_for_startup().await;
    for actor in [&original, &replacement] {
        crate::test_helpers::fixtures::serve_session_with_events(
            &mesh,
            actor,
            &host.config,
            &id,
            Some(host.config.event_sink.fanout().clone()),
        );
    }
    let replacement_remote = crate::test_helpers::fixtures::gateway_ref(&replacement).await;
    handle
        .attach_remote_session(
            id.clone(),
            crate::test_helpers::fixtures::gateway_ref(&original).await,
            "test-peer".into(),
            None,
            Some(mesh.peer_id().to_string()),
        )
        .await
        .unwrap();
    let mut attempts = 0;
    let result = handle
        .execute_session_operation(&id, operation, |sr| {
            attempts += 1;
            let attempt = attempts;
            let sr = sr.clone();
            let mesh = mesh.clone();
            let handle = handle.clone();
            let replacement = replacement.clone();
            let id = id.clone();
            Box::pin(async move {
                if attempt == 1 {
                    // A concurrent recovery installs a new actor before
                    // the old in-flight operation reports its failure.
                    handle
                        .attach_remote_session(
                            id,
                            crate::test_helpers::fixtures::gateway_ref(&replacement).await,
                            "test-peer".into(),
                            None,
                            Some(mesh.peer_id().to_string()),
                        )
                        .await
                        .map_err(|e| AgentError::Internal(e.to_string()))?;
                    return Err(AgentError::from_transport_failure(failure(
                        RemoteTransportFailureKind::ConnectionClosed,
                        certainty,
                    )));
                }
                sr.get_mode().await
            })
        })
        .await;
    if should_retry {
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(attempts, 2);
    } else {
        assert!(matches!(
            result,
            Err(SessionOperationError::OutcomeUnknown { .. })
        ));
        assert_eq!(attempts, 1);
    }
    let installed = handle.registry.lock().await.get(&id).cloned().unwrap();
    match installed.remote_actor() {
        Some(remote) => {
            assert_eq!(
                remote.peer,
                replacement_remote.id().peer_id().map(ToString::to_string)
            );
            assert_eq!(remote.actor, replacement_remote.id().sequence_id());
        }
        None => panic!("recovery created a local replacement"),
    }
}

/// Without a reachable owner the operation fails to connect and leaves the
/// bookmark as it was; no local session is made up for it.
#[tokio::test]
async fn offline_bookmark_recovers_without_local_substitution() {
    let (handle, storage, _temp) = handle_with_real_storage().await;
    let session_id = "remote-offline";
    storage
        .session_store()
        .save_remote_session_bookmark(&bookmark(session_id))
        .await
        .expect("save bookmark");

    let error = handle
        .session_ref_for_operation(session_id, SessionOperation::DiscardQueuedInput)
        .await
        .err()
        .expect("offline node must fail recovery");
    assert!(matches!(error, SessionOperationError::Connect(_)));
    assert!(
        storage
            .session_store()
            .get_session(session_id)
            .await
            .expect("local lookup")
            .is_none()
    );
    assert!(
        storage
            .session_store()
            .get_remote_session_bookmark(session_id)
            .await
            .expect("bookmark lookup")
            .is_some()
    );
}
