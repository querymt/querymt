//! Delegation under a mesh peer's authority, and the remote route of a live
//! verifier's snapshot (task 6.6); the scenarios are
//! `querymt_agent_runtime::agent::delegation_loop_fixtures`.

use std::sync::Arc;

use querymt_agent_core::events::AgentEventKind;
use querymt_agent_runtime::agent::delegation_loop_fixtures::{
    VerifyingScenario, managed_verification_cancel_scenario,
};
use querymt_agent_runtime::control::delegation_notifications::DelegationStage;
use querymt_agent_runtime::test_utils::delegation::{DelegateBehavior, TestHarness};

use querymt_agent_mesh::handle::remote_mesh::RemoteMeshExt as _;

/// Records a delegation to "agent" under the stored authority of a peer
/// with a restricted grant and waits for its end: `Ok` with the result of the
/// delegation, `Err` with the error it failed with.
async fn peer_delegation(harness: &TestHarness) -> Result<Option<String>, String> {
    use querymt_agent_runtime::agent::session_actor::TurnAuthority;
    use querymt_remote::peer_access::{ModelSelection, PeerGrant, PeerGrantKey, ProviderGrant};
    use querymt_remote::{LanDiscovery, LanMeshConfig, MeshRuntimeConfig, NodeId};
    use std::time::Duration;

    let store = Arc::new(querymt_remote::MeshAccessStore::new(
        querymt_remote::MeshStateStore::shared(
            &harness
                ._temp_dir
                .path()
                .join("mesh-identity.key.mesh_state.json"),
        )
        .unwrap(),
    ));
    let config = MeshRuntimeConfig {
        enabled: true,
        lan: Some(LanMeshConfig {
            listen: Some("/ip4/127.0.0.1/tcp/0".into()),
            discovery: LanDiscovery::None,
            directory: Default::default(),
        }),
        iroh_enabled: false,
        iroh_gso: true,
        iroh_dns: None,
        iroh_scopes: vec![],
        identity_file: Some(harness._temp_dir.path().join("mesh-identity.key")),
        request_timeout: Duration::from_secs(5),
        stream_reconnect_grace: Duration::from_secs(5),
        node_name: None,
        peers: vec![],
        auto_fallback: false,
        access: Default::default(),
    };
    let mesh = querymt_agent_mesh::bootstrap_mesh_runtime(&config, store)
        .await
        .unwrap();
    let mesh = mesh.as_mesh_handle();
    harness.delegator.set_mesh(mesh.clone());
    let store = mesh.quota_store();
    let key = PeerGrantKey {
        host: NodeId::from_peer_id(*mesh.peer_id()),
        peer: NodeId::from_peer_id(libp2p::PeerId::random()),
    };
    store
        .replace_grant(
            &key,
            uuid::Uuid::nil(),
            PeerGrant::Custom {
                sessions: true,
                filesystem: false,
                shell: false,
                providers: vec![ProviderGrant {
                    provider_id: "mock".into(),
                    models: ModelSelection::All,
                }],
            },
        )
        .await
        .unwrap();
    let principal = harness
        .config
        .provider
        .provider_route()
        .expect("the mesh provider route is installed")
        .stored_principal(&key.host.to_string(), &key.peer.to_string())
        .await
        .unwrap();
    let authority = TurnAuthority::External(principal);
    let parent = harness.parent_session_id();
    let delegation = harness
        .record_shared_delegation("agent", "Report completion without files", &authority)
        .await;
    let mut events = harness.config.subscribe_events();
    harness.config.emit_event(
        parent,
        AgentEventKind::DelegationRequested {
            delegation: delegation.clone(),
            tool_call_id: None,
            batch_id: None,
            cycle_id: None,
            handoff_from: None,
        },
    );
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let event = events.recv().await.unwrap();
            match event.kind() {
                AgentEventKind::DelegationCompleted {
                    delegation_id,
                    result,
                } if delegation_id == &delegation.public_id => {
                    break Ok(result.clone());
                }
                AgentEventKind::DelegationFailed {
                    delegation_id,
                    error,
                } if delegation_id == &delegation.public_id => {
                    break Err(error.clone());
                }
                _ => {}
            }
        }
    })
    .await
    .expect("confined child must finish")
}

#[tokio::test]
async fn custom_delegate_runs_on_host_under_its_stored_authority() {
    let harness = TestHarness::new(vec![], DelegateBehavior::AlwaysOk).await;
    let result = peer_delegation(&harness)
        .await
        .unwrap_or_else(|error| panic!("confined child failed: {error}"));
    assert!(
        result
            .as_deref()
            .is_some_and(|result| result.contains("Task complete"))
    );
}

/// A peer's delegation is refused where the member runs hooks: a hook can
/// implement admission rules the peer's grant does not know.
#[tokio::test]
async fn peer_delegation_is_refused_when_the_member_runs_hooks() {
    let harness = TestHarness::new(vec![], DelegateBehavior::SessionStartFails).await;
    let error = peer_delegation(&harness)
        .await
        .expect_err("a member with hooks refuses a peer's delegation");
    assert!(
        error.contains("delegation authority unavailable"),
        "{error}"
    );
}

/// The same where the delegating root runs hooks.
#[tokio::test]
async fn peer_delegation_is_refused_when_the_root_runs_hooks() {
    use querymt_agent_runtime::extension::scripted_stage_tests::{
        Stages, state_owner_rules_and_workspace_changes,
    };
    let stages = Stages::new(state_owner_rules_and_workspace_changes);
    let harness = TestHarness::new_with_stages(DelegateBehavior::AlwaysOk, stages).await;
    let error = peer_delegation(&harness)
        .await
        .expect_err("a root with hooks refuses a peer's delegation");
    assert!(
        error.contains("delegation authority unavailable"),
        "{error}"
    );
}

#[tokio::test]
async fn managed_verification_cancel_keeps_idle_child_and_live_cleanup_distinct_over_the_mesh() {
    managed_verification_cancel_scenario(|scenario| {
        Box::pin(async move {
            let VerifyingScenario {
                config,
                parent_id,
                delegation,
                activity,
            } = scenario;
            let config = config.clone();
            let parent_id = parent_id.to_string();
            let delegation = delegation.clone();
            let activity = activity.to_vec();

            use kameo::actor::Spawn;
            use querymt_agent_runtime::send_agent::SendAgent;
            use querymt_agent_runtime::session::backend::StorageBackend;
            let mesh = querymt_agent_mesh::test_helpers::fixtures::get_test_mesh().await;
            let owner = querymt_agent_mesh::extension::handle_with_mesh(config.clone());
            owner.set_mesh(mesh.clone());
            owner
                .load_session(querymt_agent_core::protocol::LoadSessionRequest::new(
                    parent_id.clone(),
                    std::path::PathBuf::new(),
                ))
                .await
                .unwrap();
            let expected = owner
                .observe_session_runtimes(std::slice::from_ref(&parent_id))
                .await
                .remove(&parent_id)
                .unwrap();
            assert_eq!(
                expected.phase,
                querymt_agent_runtime::agent::messages::SessionRuntimePhase::Idle
            );
            assert_eq!(
                expected.delegation_activity[0].stage,
                Some(DelegationStage::Verifying)
            );
            let manager = querymt_agent_mesh::RemoteNodeManager::spawn(
                querymt_agent_mesh::RemoteNodeManager::new(
                    config.clone(),
                    owner.registry.clone(),
                    std::sync::Arc::new(querymt_agent_runtime::agent::SessionMaterializer::new(
                        config.clone(),
                    )),
                    Some(mesh.clone()),
                    owner.ports().schedule_control().cloned(),
                )
                .with_node_name("verifier-owner".to_string()),
            );
            querymt_agent_mesh::test_helpers::fixtures::route_node_manager(mesh, &manager);
            mesh.register_actor(
                manager.clone(),
                querymt_agent_mesh::scope::scoped_node_manager_for_peer(
                    &querymt_agent_mesh::scope::MeshScopeId::lan_default(),
                    mesh.peer_id(),
                ),
            )
            .await;
            let mut viewer = querymt_agent_runtime::test_utils::TestAgent::new().await;
            viewer.handle = Arc::new(querymt_agent_mesh::extension::handle_with_mesh(
                viewer.config.clone(),
            ));
            viewer.handle.set_mesh(mesh.clone());
            let node = mesh.peer_id().to_string();
            viewer
                .storage
                .session_store()
                .save_remote_session_bookmark(
                    &querymt_agent_runtime::session::store::RemoteSessionBookmark {
                        session_id: parent_id.clone(),
                        node_id: node.clone(),
                        peer_label: "verifier-owner".into(),
                        cwd: None,
                        created_at: 0,
                        title: None,
                        fork_origin: None,
                    },
                )
                .await
                .unwrap();
            let loaded = viewer
                .handle
                .load_session(querymt_agent_core::protocol::LoadSessionRequest::new(
                    parent_id.clone(),
                    std::path::PathBuf::new(),
                ))
                .await
                .unwrap();
            let attached = viewer
                .handle
                .ext_method(querymt_agent_core::protocol::ExtRequest::new(
                    "querymt/remote/attachSession",
                    Arc::from(
                        serde_json::value::to_raw_value(
                            &serde_json::json!({"node_id": node, "session_id": parent_id}),
                        )
                        .unwrap(),
                    ),
                ))
                .await
                .unwrap();
            let attached: serde_json::Value = serde_json::from_str(attached.0.get()).unwrap();
            for snapshot in [
                &loaded.meta.as_ref().unwrap()["querymt/sessionLoadSnapshot.v1"],
                &attached["snapshot"],
            ] {
                assert_eq!(
                    snapshot["runtimeStatus"],
                    serde_json::to_value(&expected).unwrap(),
                    "actual remote route omitted existing live verifier"
                );
                let live = snapshot["delegationUpdates"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["delegationId"] == delegation.public_id)
                    .unwrap();
                assert_eq!(live["activity"], "live");
                assert_eq!(live["stage"], "verifying");
                assert_eq!(
                    live["sessionSeq"],
                    serde_json::to_value(activity[0].session_seq).unwrap()
                );
                assert!(!snapshot["audit"]["events"].as_array().unwrap().is_empty());
                let events: Vec<querymt_agent_core::events::AgentEvent> =
                    serde_json::from_value(snapshot["audit"]["events"].clone()).unwrap();
                assert_eq!(
                    snapshot["cursor"],
                    serde_json::to_value(querymt_agent_runtime::session::cursor_from_events(
                        &events
                    ))
                    .unwrap()
                );
                assert_eq!(
                    snapshot["accounting"],
                    serde_json::to_value(querymt_agent_services::accounting::snapshot_from_events(
                        &parent_id,
                        events.iter().map(|event| &event.kind),
                    ))
                    .unwrap(),
                    "idle/verifying owner snapshot must include accounting at its audit cursor"
                );
            }
            viewer.handle.shutdown().await;
            manager.kill();
            manager.wait_for_shutdown().await;
            owner.shutdown().await;
        })
    })
    .await;
}
