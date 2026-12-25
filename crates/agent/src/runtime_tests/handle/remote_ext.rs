use super::*;
#[cfg(feature = "remote")]
use querymt_agent_mesh::RemoteMeshExt as _;
#[cfg(feature = "remote")]
use querymt_agent_mesh::RemoteSessionLoadExt as _;

#[cfg(feature = "remote")]
use crate::agent::remote::RemoteNodeManager;
#[cfg(feature = "remote")]
use crate::agent::remote::scope::{MeshScopeId, scoped_node_manager_for_peer};
#[cfg(feature = "remote")]
use kameo::actor::Spawn;

#[cfg(feature = "remote")]
async fn owner_profiles_fixture(active: &str) -> (RealStorageHandleFixture, tempfile::TempDir) {
    use crate::profiles::{LocalProfileCatalog, ProfileCatalog, ProfileRuntimeManager};
    let remote = RealStorageHandleFixture::new().await;
    let dir = tempfile::tempdir().unwrap();
    write_profile(
        dir.path(),
        "alpha.toml",
        "[agent]\nprovider = 'mock'\nmodel = 'mock-model'\nsystem = 'owner default'\n",
    );
    write_profile(
        dir.path(),
        "cdr.toml",
        &QUORUM_PROFILE_TOML
            .replace("\"test\"", "\"mock\"")
            .replace("\"test-model\"", "\"mock-model\""),
    );
    let catalog: Arc<dyn ProfileCatalog> = Arc::new(
        LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build(),
    );
    remote
        .handle
        .set_profiles(Arc::new(ProfileRuntimeManager::with_infra_boxed(
            catalog,
            active,
            AgentInfra {
                plugin_registry: remote.handle.config.provider.plugin_registry(),
                storage: Some(remote.storage.clone()),
                session_mcp_attachment_source: None,
                event_fanout: None,
            },
        )));
    (remote, dir)
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn remote_create_keeps_explicit_owner_profile_and_rejects_invalid_selection() {
    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let viewer = RealStorageHandleFixture::new().await;
    viewer.handle.set_mesh(mesh.clone());
    let (owner, _dir) = owner_profiles_fixture("alpha").await;
    let (node_id, _) = register_remote_node(mesh, &owner, "profile-probe").await;
    let created = ext_method_json(
        &viewer.handle,
        "querymt/remote/createSession",
        serde_json::json!({
            "node_id": node_id, "profile_id": "cdr", "attach": false,
        }),
    )
    .await;
    let binding = owner
        .storage
        .session_store()
        .get_session_runtime_binding(created["session_id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        binding.profile_id, "cdr",
        "explicit selection must reach B, not select its active alpha profile"
    );
    assert_eq!(
        owner.handle.profiles().unwrap().active_profile_id().await,
        "alpha"
    );
    for key in ["node_id", "nodeId"] {
        let listed = ext_method_json(
            &viewer.handle,
            "querymt/profiles",
            serde_json::json!({ (key): node_id }),
        )
        .await;
        assert_eq!(
            listed["node_id"], node_id,
            "owner catalog requested via {key}"
        );
        assert!(
            listed["profiles"]
                .as_array()
                .unwrap()
                .iter()
                .any(|profile| profile["id"] == "cdr")
        );
    }
    assert!(
        viewer.handle.profiles().is_none(),
        "catalog is not borrowed from A"
    );
    let id = created["session_id"].as_str().unwrap();
    let loaded = owner
        .handle
        .load_session(crate::acp::protocol::LoadSessionRequest::new(
            id.to_owned(),
            std::path::PathBuf::new(),
        ))
        .await
        .unwrap();
    assert_eq!(
        config_option_value(&loaded.config_options.unwrap(), "profile").as_deref(),
        Some("cdr")
    );
    let attached = ext_method_json(
        &viewer.handle,
        "querymt/remote/attachSession",
        serde_json::json!({"node_id": node_id, "session_id": id}),
    )
    .await;
    assert_eq!(attached["profile_id"], "cdr");
    for bad in ["missing", " "] {
        assert!(viewer.handle.ext_method(crate::acp::protocol::ExtRequest::new("querymt/remote/createSession",
            raw_params(&serde_json::json!({"node_id": node_id, "profile_id": bad, "attach": false}).to_string()))).await.is_err());
    }
    assert_eq!(
        owner
            .storage
            .session_store()
            .list_sessions()
            .await
            .unwrap()
            .len(),
        1,
        "invalid selection must not create a default session"
    );
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn remote_profile_creation_rejects_failed_binding_without_a_session_or_memory_binding() {
    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let viewer = RealStorageHandleFixture::new().await;
    viewer.handle.set_mesh(mesh.clone());
    let (owner, _dir) = owner_profiles_fixture("alpha").await;
    let profiles = owner.handle.profiles().unwrap();
    let runtime = profiles.runtime_for_profile("cdr").await.unwrap();
    let (node_id, _) = register_remote_node(mesh, &owner, "binding-failure").await;
    owner
        .storage
        .conn_for_test()
        .lock()
        .execute_batch(
            "CREATE TABLE rejected_binding_ids (id TEXT NOT NULL);
         CREATE TRIGGER reject_profile_binding BEFORE INSERT ON profile_bindings
         BEGIN SELECT RAISE(ABORT, 'binding persistence rejected'); END;
         CREATE TRIGGER record_created_session AFTER INSERT ON sessions
         BEGIN INSERT INTO rejected_binding_ids VALUES (NEW.public_id); END;",
        )
        .unwrap();
    let error = viewer
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/remote/createSession",
            raw_params(
                &serde_json::json!({"node_id": node_id, "profile_id": "cdr", "attach": false})
                    .to_string(),
            ),
        ))
        .await
        .expect_err("remote create must fail when binding cannot be persisted");
    assert!(format!("{error:?}").contains("binding persistence rejected"));
    let id: String = owner
        .storage
        .conn_for_test()
        .lock()
        .query_row("SELECT id FROM rejected_binding_ids", [], |row| row.get(0))
        .unwrap();
    assert!(
        owner
            .storage
            .session_store()
            .list_sessions()
            .await
            .unwrap()
            .is_empty(),
        "failed creation must not leave an unbound session"
    );
    assert!(
        profiles.session_binding(&id).await.is_none(),
        "failed persistence must not install an in-memory binding"
    );
    assert!(
        runtime.handle().registry_lock().await.is_empty(),
        "no session actor materialized"
    );
    let local_error = owner
        .handle
        .new_session(NewSessionRequest::new(std::path::PathBuf::new()))
        .await
        .expect_err("local profile create must fail too");
    assert!(format!("{local_error:?}").contains("binding persistence rejected"));
    assert!(
        owner
            .storage
            .session_store()
            .list_sessions()
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        profiles
            .runtime_for_profile("alpha")
            .await
            .unwrap()
            .handle()
            .registry_lock()
            .await
            .is_empty()
    );
    owner
        .storage
        .conn_for_test()
        .lock()
        .execute_batch("DROP TRIGGER reject_profile_binding")
        .unwrap();
    let created = ext_method_json(
        &viewer.handle,
        "querymt/remote/createSession",
        serde_json::json!({"node_id": node_id, "profile_id": "cdr", "attach": false}),
    )
    .await;
    assert_eq!(
        owner
            .storage
            .session_store()
            .get_session_runtime_binding(created["session_id"].as_str().unwrap())
            .await
            .unwrap()
            .unwrap()
            .profile_id,
        "cdr"
    );
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn remote_delegate_child_reuses_session_listing_attach_and_bookmarked_load() {
    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let viewer = RealStorageHandleFixture::new().await;
    viewer.handle.set_mesh(mesh.clone());
    let (owner, _dir) = owner_profiles_fixture("cdr").await;
    let (node_id, _) = register_remote_node(mesh, &owner, "delegate-child").await;
    let parent = owner
        .handle
        .new_session(NewSessionRequest::new(std::path::PathBuf::new()))
        .await
        .unwrap();
    let profiles = owner.handle.profiles().unwrap();
    let runtime = profiles.runtime_for_profile("cdr").await.unwrap();
    let delegate = runtime.delegate("coder").unwrap();
    let (child_id, child_ref) = delegate
        .create_delegation_session(None, parent.session_id.to_string())
        .await
        .unwrap();
    let mut binding = runtime.session_binding();
    binding.agent_id = Some("coder".into());
    profiles
        .set_session_binding(&child_id, binding)
        .await
        .unwrap();
    profiles.set_active_profile("alpha").await.unwrap();
    child_ref.set_mode(AgentMode::Review).await.unwrap();
    delegate
        .local()
        .unwrap()
        .config
        .event_sink
        .emit_durable(
            &child_id,
            AgentEventKind::PromptReceived {
                slash_command: None,
                content: "Delegate conversation".into(),
                message_id: None,
            },
        )
        .await
        .unwrap();

    for scope in ["root", "all"] {
        let listed = viewer
            .handle
            .list_sessions(
                serde_json::from_value(serde_json::json!({
                    "_meta": {"session_scope": scope, "remoteNodeIds": [node_id]}
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let child = listed
            .sessions
            .iter()
            .find(|session| session.session_id.to_string() == child_id);
        if scope == "root" {
            assert!(child.is_none());
        } else {
            let meta = child.unwrap().meta.as_ref().unwrap();
            assert_eq!(meta["nodeId"], node_id);
            assert_eq!(meta["parentSessionId"], parent.session_id.to_string());
            assert_eq!(meta["forkOrigin"], "delegation");
        }
    }
    let store = viewer.storage.session_store();
    assert!(
        store
            .get_remote_session_bookmark(&child_id)
            .await
            .unwrap()
            .is_none()
    );
    let loaded = viewer
        .handle
        .load_session(LoadSessionRequest::new(
            child_id.clone(),
            std::path::PathBuf::new(),
        ))
        .await
        .unwrap();
    assert_eq!(loaded.meta.as_ref().unwrap()["nodeId"], node_id);
    assert_eq!(
        store
            .get_remote_session_bookmark(&child_id)
            .await
            .unwrap()
            .unwrap()
            .node_id,
        node_id
    );

    let attached = ext_method_json(
        &viewer.handle,
        "querymt/remote/attachSession",
        serde_json::json!({"node_id": node_id, "session_id": child_id}),
    )
    .await;
    assert_eq!(attached["profile_id"], "cdr");
    assert_eq!(attached["config_options"][0]["currentValue"], "review");
    assert!(
        attached["snapshot"]["audit"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| {
                event["kind"]["type"] == "prompt_received"
                    && event["kind"]["data"]["content"] == "Delegate conversation"
            })
    );
    let loaded = viewer
        .handle
        .load_session(LoadSessionRequest::new(
            child_id.clone(),
            std::path::PathBuf::new(),
        ))
        .await
        .unwrap();
    assert_eq!(loaded.meta.as_ref().unwrap()["nodeId"], node_id);
    let bookmark = viewer
        .storage
        .session_store()
        .get_remote_session_bookmark(&child_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bookmark.node_id, node_id);
    assert!(
        viewer
            .storage
            .session_store()
            .get_session(&child_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn remote_delegate_controls_reach_owner_and_preserve_revision_errors() {
    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let viewer = RealStorageHandleFixture::new().await;
    viewer.handle.set_mesh(mesh.clone());
    assert!(
        crate::control::capabilities::get_capabilities(&viewer.handle)
            .methods
            .iter()
            .any(|method| method == "querymt/session/delegateModels")
    );
    let (owner, _dir) = owner_profiles_fixture("cdr").await;
    owner.handle.set_mesh(mesh.clone());
    let (node_id, _) = register_remote_node(mesh, &owner, "delegate-probe").await;
    let created = owner
        .handle
        .new_session(NewSessionRequest::new(std::path::PathBuf::new()))
        .await
        .unwrap();
    let session_id: &str = created.session_id.0.as_ref();
    owner.handle.stop_session(session_id).await.unwrap();
    let listed = viewer
        .handle
        .list_sessions(
            serde_json::from_value(serde_json::json!({"_meta": {"remoteNodeIds": [node_id]}}))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        listed
            .sessions
            .iter()
            .any(|entry| entry.session_id == created.session_id)
    );
    let viewer_store = viewer.storage.session_store();
    assert!(
        viewer_store
            .get_remote_session_bookmark(session_id)
            .await
            .unwrap()
            .is_none()
    );
    let params = serde_json::json!({"session_id": session_id});
    let direct = ext_method_json(
        &owner.handle,
        "querymt/session/delegateModels",
        params.clone(),
    )
    .await;
    assert_eq!(
        direct["assignments"].as_array().unwrap().len(),
        2,
        "owner has coder and reviewer"
    );
    let result = viewer
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/session/delegateModels",
            raw_params(&params.to_string()),
        ))
        .await;
    assert!(
        result.is_ok(),
        "A must read B's delegate roles, got {result:?}"
    );
    let proxied: serde_json::Value = serde_json::from_str(result.unwrap().0.get()).unwrap();
    assert_eq!(proxied, direct);
    assert_eq!(
        viewer_store
            .get_remote_session_bookmark(session_id)
            .await
            .unwrap()
            .unwrap()
            .node_id,
        node_id
    );
    let writer = RealStorageHandleFixture::new().await;
    writer.handle.set_mesh(mesh.clone());
    writer
        .handle
        .list_sessions(
            serde_json::from_value(serde_json::json!({"_meta": {"remoteNodeIds": [node_id]}}))
                .unwrap(),
        )
        .await
        .unwrap();
    let writer_store = writer.storage.session_store();
    assert!(
        writer_store
            .get_remote_session_bookmark(session_id)
            .await
            .unwrap()
            .is_none()
    );
    let mut events = viewer.handle.subscribe_events();
    let request = serde_json::json!({"session_id": session_id, "agent_id": "coder", "model_id": "mock/mock-model", "node_id": node_id, "reasoning_effort": "high", "expected_revision": direct["revision"]});
    let set = ext_method_json(
        &writer.handle,
        "querymt/session/setDelegateModel",
        request.clone(),
    )
    .await;
    assert_eq!(
        writer_store
            .get_remote_session_bookmark(session_id)
            .await
            .unwrap()
            .unwrap()
            .node_id,
        node_id
    );
    assert_eq!(set["model"]["node_id"], node_id);
    assert_eq!(set["reasoning_effort"], "high");
    let notified = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let event = events.recv().await.unwrap();
            if matches!(event.kind(), AgentEventKind::DelegateModelsChanged { .. }) {
                break event;
            }
        }
    })
    .await
    .expect("owner change must reach A through the existing relay");
    assert_eq!(notified.session_id(), session_id);
    let read = ext_method_json(
        &owner.handle,
        "querymt/session/delegateModels",
        params.clone(),
    )
    .await;
    let coder = read["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|role| role["agent_id"] == "coder")
        .unwrap();
    assert!(
        coder["model"]["node_id"].is_null(),
        "B-local model persists owner-local, not A-local"
    );
    async fn get_error(
        handle: &AgentRuntime,
        request: serde_json::Value,
    ) -> agent_client_protocol::Error {
        handle
            .ext_method(crate::acp::protocol::ExtRequest::new(
                "querymt/session/setDelegateModel",
                raw_params(&request.to_string()),
            ))
            .await
            .unwrap_err()
    }
    let owner_error = get_error(&owner.handle, request.clone()).await;
    let proxy_error = get_error(&viewer.handle, request).await;
    assert_eq!(
        serde_json::to_value(owner_error).unwrap(),
        serde_json::to_value(proxy_error).unwrap(),
        "revision conflicts must survive proxying unchanged"
    );
    let clear = ext_method_json(&viewer.handle, "querymt/session/setDelegateModel", serde_json::json!({"session_id": session_id, "agent_id": "coder", "model_id": null, "expected_revision": set["revision"]})).await;
    assert!(clear["model"].is_null());
    assert_eq!(
        clear["reasoning_effort"], "high",
        "omitted reasoning survives mesh serialization"
    );
    let reset = ext_method_json(&viewer.handle, "querymt/session/setDelegateModel", serde_json::json!({"session_id": session_id, "agent_id": "coder", "model_id": null, "reasoning_effort": null, "expected_revision": clear["revision"]})).await;
    assert!(reset["reasoning_effort"].is_null());
    assert!(
        viewer
            .storage
            .session_store()
            .get_session(session_id)
            .await
            .unwrap()
            .is_none(),
        "A cannot persist shadow routing"
    );
    let mut stale = viewer_store
        .get_remote_session_bookmark(session_id)
        .await
        .unwrap()
        .unwrap();
    stale.session_id = uuid::Uuid::now_v7().to_string();
    viewer_store
        .save_remote_session_bookmark(&stale)
        .await
        .unwrap();
    let missing = viewer
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/session/delegateModels",
            raw_params(&serde_json::json!({"session_id": stale.session_id}).to_string()),
        ))
        .await
        .unwrap_err();
    assert_eq!(
        missing.code,
        agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND
    );
    assert_eq!(missing.data.unwrap()["sessionId"], stale.session_id);

    viewer.handle.clear_mesh();
    let offline = viewer
        .handle
        .ext_method(crate::acp::protocol::ExtRequest::new(
            "querymt/session/delegateModels",
            raw_params(&params.to_string()),
        ))
        .await
        .expect_err("offline owner cannot fall back to A");
    assert_eq!(offline.data.unwrap()["sessionId"], session_id);
}

/// The runtime a node manager answers for, as the mesh extension sets it when
/// the runtime's extensions start.
#[cfg(feature = "remote")]
fn owner_runtime(handle: &Arc<AgentRuntime>) -> querymt_agent_mesh::node_manager::OwnerRuntime {
    let runtime = querymt_agent_mesh::node_manager::OwnerRuntime::default();
    runtime.set(Arc::downgrade(handle));
    runtime
}

#[cfg(feature = "remote")]
async fn register_remote_node(
    mesh: &crate::agent::remote::mesh::MeshHandle,
    remote: &RealStorageHandleFixture,
    node_name: &str,
) -> (String, kameo::actor::ActorRef<RemoteNodeManager>) {
    // The remote node is in the mesh, so its sessions are served through gateways.
    remote.handle.set_mesh(mesh.clone());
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
    .with_session_hosts(remote.handle.ports().session_hosts())
    .with_profile_host(remote.handle.ports().profile_host().cloned())
    .with_runtime(owner_runtime(&remote.handle))
    .with_node_name(node_name.to_string());
    let node_manager_ref = RemoteNodeManager::spawn(node_manager);
    crate::agent::remote::test_helpers::fixtures::route_node_manager(mesh, &node_manager_ref);

    let per_peer_name = scoped_node_manager_for_peer(&MeshScopeId::lan_default(), &peer_id);
    mesh.register_actor(node_manager_ref.clone(), per_peer_name)
        .await;
    (node_id, node_manager_ref)
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn test_querymt_remote_sessions_returns_shared_shape() {
    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let f = RealStorageHandleFixture::new().await;
    f.handle.set_mesh(mesh.clone());

    let remote = RealStorageHandleFixture::new().await;
    let (node_id, node_manager_ref) = register_remote_node(mesh, &remote, "peer-remote").await;

    node_manager_ref
        .ask(crate::agent::remote::CreateRemoteSession {
            cwd: Some("/tmp/remote-a".to_string()),
        })
        .await
        .expect("create remote session");

    let listed = ext_method_json(
        &f.handle,
        "querymt/remote/sessions",
        serde_json::json!({ "node_id": node_id, "offset": 0, "limit": 20 }),
    )
    .await;

    assert_eq!(listed["node_id"], node_id);
    assert!(listed["sessions"].is_array());
    assert_eq!(listed["total_count"], 1);
    let first = &listed["sessions"][0];
    assert_eq!(first["node_id"], listed["node_id"]);
    assert!(first["id"].is_string());
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn remote_owner_lifecycle_updates_and_filters_before_paging() {
    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let remote = RealStorageHandleFixture::new().await;
    let (_node_id, manager) = register_remote_node(mesh, &remote, "lifecycle-owner").await;
    let store = remote.handle.config.provider.history_store();
    for index in 0..25 {
        store
            .create_session(
                Some(format!("Lifecycle {index}")),
                Some(std::path::PathBuf::from("/remote/work")),
                None,
                None,
            )
            .await
            .expect("persist owner session");
    }
    let unfiltered = manager
        .ask(crate::agent::remote::ListRemoteSessions {
            offset: Some(0),
            limit: Some(100),
        })
        .await
        .expect("list owner sessions");
    for session in unfiltered.sessions.iter().take(10) {
        store
            .patch_session_lifecycle(
                &session.session_id,
                &crate::session::lifecycle::SessionLifecyclePatch {
                    resolved: Some(true),
                    archived: None,
                    ..Default::default()
                },
            )
            .await
            .expect("resolve first unfiltered page");
    }
    let member = crate::delegation::roster::RemoteMember::new(
        "lifecycle-owner".to_string(),
        Some(_node_id.clone()),
    );
    let viewer = RealStorageHandleFixture::new().await;
    viewer.handle.set_mesh(mesh.clone());
    let state = crate::delegation::roster::MemberAgent::Remote(member)
        .set_session_lifecycle(
            &viewer.handle,
            &unfiltered.sessions[10].session_id,
            crate::session::lifecycle::SessionLifecyclePatch {
                resolved: None,
                archived: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("patch lifecycle via the remote member");
    assert!(state.archived);
    let read = manager
        .ask(crate::agent::remote::GetRemoteSessionLifecycle {
            session_id: state.session_id.clone(),
        })
        .await
        .expect("read owner lifecycle");
    assert!(read.archived);

    let request = |offset| crate::agent::remote::ListRemoteSessionsWithLifecycle {
        offset: Some(offset),
        limit: Some(10),
        cwd: Some("/remote/work".to_string()),
        scope: crate::session::projection::SessionScope::All,
        lifecycle: crate::session::lifecycle::SessionLifecycleFilter {
            resolution: crate::session::lifecycle::ResolutionFilter::Open,
            archive: crate::session::lifecycle::ArchiveFilter::Excluded,
        },
    };
    let first_page = manager
        .ask(request(0))
        .await
        .expect("owner filters lifecycle before paging");
    assert_eq!(first_page.total_count, 14);
    assert_eq!(first_page.sessions.len(), 10);
    assert_eq!(first_page.next_offset, Some(10));
    assert!(
        first_page
            .sessions
            .iter()
            .all(|session| !session.lifecycle.resolved && !session.lifecycle.archived)
    );

    let second_page = manager.ask(request(10)).await.expect("second owner page");
    assert_eq!(second_page.total_count, 14);
    assert_eq!(second_page.sessions.len(), 4);
    assert_eq!(second_page.next_offset, None);
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn lifecycle_query_remote_owner_scopes_relationships_and_live_metadata() {
    use crate::agent::remote::{
        GetRemoteSessionLifecycle, ListRemoteSessionsWithLifecycle, SetRemoteSessionLifecycle,
    };
    use crate::session::lifecycle::{
        ArchiveFilter, ResolutionFilter, SessionLifecycleFilter, SessionLifecyclePatch,
    };
    use crate::session::projection::SessionScope;

    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let local = RealStorageHandleFixture::new().await;
    local.handle.set_mesh(mesh.clone());
    let owner = RealStorageHandleFixture::new().await;
    let (node_id, manager) = register_remote_node(mesh, &owner, "scoped-owner").await;
    let root = manager
        .ask(crate::agent::remote::CreateRemoteSession {
            cwd: Some("/remote/work".into()),
        })
        .await
        .expect("create live owner session");
    let store = owner.handle.config.provider.history_store();
    let fork = store
        .create_session(
            Some("Archived fork".into()),
            Some("/remote/work".into()),
            Some(root.session_id.clone()),
            Some(crate::session::domain::ForkOrigin::User),
        )
        .await
        .expect("create persisted fork");
    let delegate = store
        .create_session(
            Some("Archived delegate".into()),
            Some("/remote/elsewhere".into()),
            Some(root.session_id.clone()),
            Some(crate::session::domain::ForkOrigin::Delegation),
        )
        .await
        .expect("create persisted delegate");
    for id in [&fork.public_id, &delegate.public_id] {
        manager
            .ask(SetRemoteSessionLifecycle {
                session_id: id.clone(),
                patch: SessionLifecyclePatch {
                    resolved: Some(true),
                    archived: Some(true),
                    ..Default::default()
                },
            })
            .await
            .expect("resolve and archive child at owner");
    }
    // Each lifecycle dimension must exclude a same-workspace user fork independently.
    for (resolved, archived) in [(false, true), (true, false)] {
        let excluded = store
            .create_session(
                None,
                Some("/remote/work".into()),
                Some(root.session_id.clone()),
                Some(crate::session::domain::ForkOrigin::User),
            )
            .await
            .expect("create nonmatching fork");
        store
            .patch_session_lifecycle(
                &excluded.public_id,
                &SessionLifecyclePatch {
                    resolved: Some(resolved),
                    archived: Some(archived),
                    ..Default::default()
                },
            )
            .await
            .expect("set nonmatching fork lifecycle");
    }
    let request = ListRemoteSessionsWithLifecycle {
        offset: None,
        limit: Some(0),
        cwd: Some("/remote/work/".into()),
        scope: SessionScope::Forks,
        lifecycle: SessionLifecycleFilter {
            resolution: ResolutionFilter::Resolved,
            archive: ArchiveFilter::Only,
        },
    };
    let forks = manager
        .ask(request.clone())
        .await
        .expect("filtered fork page");
    assert_eq!(forks.total_count, 1);
    assert_eq!(forks.sessions.len(), 1, "zero limit is clamped to one");
    assert_eq!(forks.next_offset, None);
    let row = &forks.sessions[0];
    assert_eq!(row.session.session_id, fork.public_id);
    assert_eq!(
        row.session.parent_session_id.as_deref(),
        Some(root.session_id.as_str())
    );
    assert_eq!(row.session.fork_origin.as_deref(), Some("user"));
    assert_eq!(row.session.actor_id, 0);
    assert_eq!(row.session.runtime_state.as_deref(), Some("persisted"));
    assert_eq!(row.session.title.as_deref(), Some("Archived fork"));
    assert!(row.lifecycle.resolved && row.lifecycle.archived);
    assert!(row.lifecycle.resolved_at.is_some() && row.lifecycle.archived_at.is_some());
    let delegates = manager
        .ask(ListRemoteSessionsWithLifecycle {
            scope: SessionScope::Delegates,
            cwd: None,
            limit: None,
            ..request.clone()
        })
        .await
        .expect("delegate scope crosses workspaces only when requested");
    assert_eq!(delegates.total_count, 1);
    assert_eq!(delegates.sessions[0].session.session_id, delegate.public_id);
    let children = manager
        .ask(ListRemoteSessionsWithLifecycle {
            scope: SessionScope::Children,
            cwd: None,
            limit: None,
            lifecycle: SessionLifecycleFilter::default(),
            ..request.clone()
        })
        .await
        .expect("children include forks and delegates");
    assert_eq!(children.total_count, 4);
    assert_eq!(children.sessions.len(), 4);
    assert!(
        children
            .sessions
            .iter()
            .all(|row| row.session.parent_session_id.as_deref() == Some(root.session_id.as_str()))
    );
    let roots = manager
        .ask(ListRemoteSessionsWithLifecycle {
            scope: SessionScope::Root,
            cwd: None,
            limit: None,
            lifecycle: SessionLifecycleFilter::default(),
            ..request.clone()
        })
        .await
        .expect("root scope includes live owner metadata");
    assert_eq!(roots.total_count, 1);
    assert_eq!(roots.sessions[0].session.session_id, root.session_id);
    assert_ne!(roots.sessions[0].session.actor_id, 0);
    assert_eq!(
        roots.sessions[0].session.runtime_state.as_deref(),
        Some("idle")
    );
    assert_eq!(roots.sessions[0].session.parent_session_id, None);
    assert!(!roots.sessions[0].lifecycle.resolved);
    let exhausted = manager
        .ask(ListRemoteSessionsWithLifecycle {
            offset: Some(1),
            ..request
        })
        .await
        .expect("offset after last matching fork");
    assert_eq!(exhausted.total_count, 1);
    assert!(exhausted.sessions.is_empty());
    assert_eq!(exhausted.next_offset, None);

    let local_store = local.handle.config.provider.history_store();
    local_store
        .save_remote_session_bookmark(&crate::session::store::RemoteSessionBookmark {
            session_id: fork.public_id.clone(),
            node_id: node_id.clone(),
            peer_label: "scoped-owner".into(),
            cwd: Some("/remote/work".into()),
            created_at: 0,
            title: None,
            fork_origin: None,
        })
        .await
        .expect("bookmark owner fork");
    let sessions = crate::api::AgentSessions::new(
        local.handle,
        local.storage.view_store().expect("view store"),
        local_store,
        None,
    );
    let page = sessions
        .list_with_lifecycle(
            crate::api::ListSessionsOptions {
                remote: crate::api::RemoteSessionMode::Bookmarks,
                ..Default::default()
            },
            SessionLifecycleFilter::default(),
        )
        .await
        .expect("enrich bookmark from authoritative online owner");
    assert_eq!(
        page.groups[0].sessions[0].summary.node_id.as_deref(),
        Some(node_id.as_str())
    );
    assert_eq!(
        page.groups[0].sessions[0].lifecycle.as_ref(),
        Some(&row.lifecycle)
    );
    let error = manager
        .ask(GetRemoteSessionLifecycle {
            session_id: "missing-owner-session".into(),
        })
        .await
        .expect_err("unknown owner session must not become known-open");
    assert!(error.to_string().contains("not found"));
    let error = manager
        .ask(SetRemoteSessionLifecycle {
            session_id: "missing-owner-session".into(),
            patch: SessionLifecyclePatch {
                resolved: Some(true),
                archived: None,
                ..Default::default()
            },
        })
        .await
        .expect_err("unknown owner session must not be created by a patch");
    assert!(error.to_string().contains("not found"));
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn lifecycle_location_conflicts_reject_get_patch_and_acp_hydration() {
    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let local = RealStorageHandleFixture::new().await;
    local.handle.set_mesh(mesh.clone());
    let owner = RealStorageHandleFixture::new().await;
    let (node_id, _manager) = register_remote_node(mesh, &owner, "lifecycle-owner").await;
    let owner_store = owner.handle.config.provider.history_store();

    let owner_session = owner_store
        .create_session(None, None, None, None)
        .await
        .expect("create remote owner session");
    owner_store
        .patch_session_lifecycle(
            &owner_session.public_id,
            &crate::session::lifecycle::SessionLifecyclePatch {
                resolved: Some(true),
                archived: None,
                ..Default::default()
            },
        )
        .await
        .expect("resolve remote owner session");

    let local_store = local.handle.config.provider.history_store();
    let collision = local_store
        .create_session(None, None, None, None)
        .await
        .expect("create colliding local session");
    local
        .storage
        .conn_for_test()
        .lock()
        .execute(
            "UPDATE sessions SET public_id = ?1 WHERE public_id = ?2",
            rusqlite::params![owner_session.public_id, collision.public_id],
        )
        .expect("assign colliding public id");
    local_store
        .save_remote_session_bookmark(&crate::session::store::RemoteSessionBookmark {
            session_id: owner_session.public_id.clone(),
            node_id: node_id.clone(),
            peer_label: "lifecycle-owner".into(),
            cwd: None,
            created_at: 0,
            title: None,
            fork_origin: None,
        })
        .await
        .expect("bookmark colliding owner session");

    let get_error = local
        .handle
        .get_session_lifecycle_unloaded(&owner_session.public_id)
        .await
        .expect_err("conflicting location must not route to remote owner");
    assert!(get_error.to_string().contains("Session location conflict"));
    let patch_error = local
        .handle
        .patch_session_lifecycle_unloaded(
            &owner_session.public_id,
            &crate::session::lifecycle::SessionLifecyclePatch {
                resolved: Some(false),
                archived: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect_err("conflicting location must not patch either owner");
    assert!(
        patch_error
            .to_string()
            .contains("Session location conflict")
    );

    let list_error = crate::api::AgentSessions::list_for_acp_with_runtime(
        &local.handle,
        local.storage.view_store().expect("view store"),
        crate::acp::protocol::ListSessionsRequest::new(),
    )
    .await
    .expect_err("local ACP hydration must reject an ambiguous owner");
    assert!(list_error.to_string().contains("Session location conflict"));

    let local_state = local_store
        .get_session_lifecycle(&owner_session.public_id)
        .await
        .expect("read local collision state");
    assert!(!local_state.resolved);
    assert!(!local_state.archived);
    let owner_state = owner_store
        .get_session_lifecycle(&owner_session.public_id)
        .await
        .expect("read remote owner state");
    assert!(owner_state.resolved);
    assert!(!owner_state.archived);

    let bookmark_only = owner_store
        .create_session(None, None, None, None)
        .await
        .expect("create bookmark-only owner session");
    owner_store
        .patch_session_lifecycle(
            &bookmark_only.public_id,
            &crate::session::lifecycle::SessionLifecyclePatch {
                resolved: Some(true),
                archived: None,
                ..Default::default()
            },
        )
        .await
        .expect("resolve bookmark-only owner session");
    local_store
        .save_remote_session_bookmark(&crate::session::store::RemoteSessionBookmark {
            session_id: bookmark_only.public_id.clone(),
            node_id,
            peer_label: "lifecycle-owner".into(),
            cwd: None,
            created_at: 0,
            title: None,
            fork_origin: None,
        })
        .await
        .expect("bookmark remote-only owner session");
    let owner_read = local
        .handle
        .get_session_lifecycle_unloaded(&bookmark_only.public_id)
        .await
        .expect("bookmark-only ID resolves to its remote owner");
    assert!(owner_read.resolved);
    local
        .handle
        .patch_session_lifecycle_unloaded(
            &bookmark_only.public_id,
            &crate::session::lifecycle::SessionLifecyclePatch {
                resolved: None,
                archived: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("bookmark-only patch routes to the owner");
    let owner_after_patch = owner_store
        .get_session_lifecycle(&bookmark_only.public_id)
        .await
        .expect("read patched owner state");
    assert!(owner_after_patch.resolved);
    assert!(owner_after_patch.archived);

    let lifecycle_list = crate::api::AgentSessions::new(
        local.handle,
        local.storage.view_store().expect("view store"),
        local_store,
        None,
    );
    let list_error = lifecycle_list
        .list_with_lifecycle(
            crate::api::ListSessionsOptions {
                remote: crate::api::RemoteSessionMode::None,
                ..Default::default()
            },
            crate::session::lifecycle::SessionLifecycleFilter {
                resolution: crate::session::lifecycle::ResolutionFilter::Open,
                archive: crate::session::lifecycle::ArchiveFilter::Any,
            },
        )
        .await
        .expect_err("lifecycle list must reject a local/bookmark ownership conflict");
    assert!(list_error.to_string().contains("Session location conflict"));
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn acp_remote_lifecycle_filter_uses_owner_before_page_and_includes_metadata() {
    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let f = RealStorageHandleFixture::new().await;
    f.handle.set_mesh(mesh.clone());
    let remote = RealStorageHandleFixture::new().await;
    let (node_id, manager) = register_remote_node(mesh, &remote, "filtered-owner").await;
    let store = remote.handle.config.provider.history_store();
    for index in 0..30 {
        store
            .create_session(
                Some(format!("Remote session {index}")),
                Some(std::path::PathBuf::from("/remote/work")),
                None,
                None,
            )
            .await
            .expect("persist remote session");
    }
    let all_sessions = manager
        .ask(crate::agent::remote::ListRemoteSessions {
            offset: Some(0),
            limit: Some(100),
        })
        .await
        .expect("list all owner sessions");
    for session in all_sessions.sessions.iter().take(10) {
        store
            .patch_session_lifecycle(
                &session.session_id,
                &crate::session::lifecycle::SessionLifecyclePatch {
                    resolved: Some(true),
                    archived: None,
                    ..Default::default()
                },
            )
            .await
            .expect("resolve first owner page");
    }

    let mut meta = crate::acp::protocol::Meta::new();
    meta.insert("remoteNodeIds".into(), serde_json::json!([node_id]));
    meta.insert(
        "querymt".into(),
        serde_json::json!({
            "sessionFilters": { "resolution": "open", "archive": "excluded" }
        }),
    );
    let request = |cursor| {
        crate::acp::protocol::ListSessionsRequest::new()
            .cwd("/remote/work")
            .meta(meta.clone())
            .cursor(cursor)
    };
    let first_page = crate::api::AgentSessions::list_for_acp_with_runtime(
        &f.handle,
        f.storage.view_store().expect("view store"),
        request(None),
    )
    .await
    .expect("owner-filtered first ACP page");
    assert_eq!(first_page.sessions.len(), 10);
    assert_eq!(first_page.next_cursor.as_deref(), Some("remote:0:10:live"));
    for session in &first_page.sessions {
        let lifecycle = session
            .meta
            .as_ref()
            .and_then(|meta| meta.get("querymt"))
            .and_then(|meta| meta.get("lifecycle"))
            .expect("authoritative owner lifecycle metadata");
        assert_eq!(lifecycle["resolved"], false);
        assert_eq!(lifecycle["archived"], false);
        assert!(lifecycle["resolved_at"].is_null());
        assert!(lifecycle["archived_at"].is_null());
    }

    let second_page = crate::api::AgentSessions::list_for_acp_with_runtime(
        &f.handle,
        f.storage.view_store().expect("view store"),
        request(first_page.next_cursor),
    )
    .await
    .expect("owner-filtered second ACP page");
    assert_eq!(second_page.sessions.len(), 10);
    assert_eq!(second_page.next_cursor, None);
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn test_remote_profile_from_owner_reaches_list_attach_and_bookmarked_load() {
    use crate::profiles::{LocalProfileCatalog, ProfileCatalog, ProfileRuntimeManager};

    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let f = RealStorageHandleFixture::new().await;
    f.handle.set_mesh(mesh.clone());
    let mut remote = RealStorageHandleFixture::new().await;
    let db_dir = tempfile::tempdir().unwrap();
    let db_path = db_dir.path().join("owner.sqlite");
    remote.storage = Arc::new(
        crate::session::sqlite_storage::SqliteStorage::connect(db_path.clone())
            .await
            .unwrap(),
    );
    let (rebuilt, rebuilt_schedules) = crate::local_handle_with_schedules(Arc::new(
        AgentConfigBuilder::new(
            remote.handle.config.provider.plugin_registry(),
            remote.storage.clone(),
            LLMParams::new().provider("mock").model("raw-manager-model"),
        )
        .build(),
    ));
    remote.handle = Arc::new(rebuilt);
    remote.schedules = rebuilt_schedules;
    let (node_id, node_manager) = register_remote_node(mesh, &remote, "owner").await;
    let profile_dir = tempfile::tempdir().unwrap();
    write_profile(
        profile_dir.path(),
        "alpha.toml",
        "[agent]\nprovider = 'mock'\nmodel = 'owner-model'\nsystem = 'owner alpha'\n",
    );
    write_profile(
        profile_dir.path(),
        "beta.toml",
        "[agent]\nprovider = 'mock'\nmodel = 'different-model'\nsystem = 'owner beta'\n",
    );
    let catalog: Arc<dyn ProfileCatalog> = Arc::new(
        LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(profile_dir.path())
            .build(),
    );
    let plugins = remote.handle.config.provider.plugin_registry();
    let mut mock = MockLlmProvider::new();
    mock.expect_chat().returning(|_| {
        Ok(crate::test_utils::MockChatResponse::text_only("completed on owner").into())
    });
    mock.expect_chat_with_tools().returning(|_, _| {
        Ok(crate::test_utils::MockChatResponse::text_only("completed on owner").into())
    });
    plugins.register_static(Arc::new(TestProviderFactory::new(SharedLlmProvider {
        inner: Arc::new(Mutex::new(mock)),
        tools: vec![].into_boxed_slice(),
    })));
    let profiles = Arc::new(ProfileRuntimeManager::with_infra_boxed(
        catalog.clone(),
        "alpha",
        AgentInfra {
            plugin_registry: plugins.clone(),
            storage: Some(remote.storage.clone()),
            session_mcp_attachment_source: None,
            event_fanout: None,
        },
    ));
    // Installing profiles after mesh publication must still affect remote creation.
    remote.handle.set_profiles(profiles.clone());
    let created = node_manager
        .ask(crate::agent::remote::CreateRemoteSession { cwd: None })
        .await
        .expect("create owner session");
    remote
        .handle
        .load_session(crate::acp::protocol::LoadSessionRequest::new(
            created.session_id.clone(),
            std::path::PathBuf::new(),
        ))
        .await
        .expect("mesh-created session must load directly on its owner");
    let runtime = profiles.active_runtime().await.unwrap();
    let owner_handle = runtime.agent().handle();
    let owner_ref = owner_handle
        .registry
        .lock()
        .await
        .get(&created.session_id)
        .cloned()
        .unwrap();
    let profile = profiles
        .list_profiles()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.id == "alpha")
        .unwrap();
    assert_eq!(
        owner_ref
            .get_session_control()
            .await
            .unwrap()
            .effective_model
            .model,
        "owner-model"
    );
    let result = owner_ref
        .prompt_agent(crate::acp::protocol::PromptRequest::new(
            created.session_id.clone(),
            vec!["finish on B".into()],
        ))
        .await
        .expect("owner-only prompt completes");
    assert_eq!(
        result.stop_reason,
        crate::acp::protocol::StopReason::EndTurn
    );
    let history_before = remote
        .storage
        .session_store()
        .get_history(&created.session_id)
        .await
        .unwrap();
    assert!(
        history_before
            .iter()
            .any(|message| message.role == querymt::chat::ChatRole::Assistant)
    );
    profiles.set_active_profile("beta").await.unwrap();
    owner_ref.set_mode(AgentMode::Plan).await.unwrap();
    owner_ref
        .set_reasoning_effort(Some(ReasoningEffort::High))
        .await
        .unwrap();

    let listed = ext_method_json(
        &f.handle,
        "querymt/remote/sessions",
        serde_json::json!({ "node_id": node_id }),
    )
    .await;
    assert_eq!(listed["sessions"][0]["profile_id"], profile.id);
    assert_eq!(listed["sessions"][0]["profile_label"], profile.name);

    let attached = ext_method_json(
        &f.handle,
        "querymt/remote/attachSession",
        serde_json::json!({
            "node_id": node_id, "session_id": created.session_id,
        }),
    )
    .await;
    assert_eq!(attached["profile_id"], profile.id);
    assert_eq!(attached["profile_label"], profile.name);
    assert_eq!(attached["config_options"].as_array().map(Vec::len), Some(3));
    assert_eq!(attached["config_options"][1]["currentValue"], "high");
    assert_eq!(attached["config_options"][2]["id"], "model");
    assert_eq!(
        attached["config_options"][2]["_meta"]["querymt"]["modelEntry"]["provider"],
        "mock"
    );
    assert_eq!(attached["config_options"][0]["id"], "mode");
    assert_eq!(attached["config_options"][0]["currentValue"], "plan");
    let attachment_id =
        installed_attachment_id(&f.handle, &created.session_id, "remote attachment").await;

    let resumed = SendAgent::resume_session(
        &*f.handle,
        crate::acp::protocol::ResumeSessionRequest::new(
            created.session_id.clone(),
            std::path::PathBuf::new(),
        ),
    )
    .await
    .expect("bookmarked resume uses the remote owner");
    assert_eq!(
        serde_json::to_value(resumed).unwrap()["configOptions"],
        attached["config_options"]
    );
    assert!(
        f.storage
            .session_store()
            .get_session(&created.session_id)
            .await
            .unwrap()
            .is_none()
    );
    let response = f
        .handle
        .load_session(crate::acp::protocol::LoadSessionRequest::new(
            SessionId::from(created.session_id.clone()),
            std::path::PathBuf::new(),
        ))
        .await
        .expect("bookmarked remote load");
    let json = serde_json::to_value(response).expect("serialize load response");
    assert_eq!(json["_meta"]["profileId"], profile.id);
    assert_eq!(json["_meta"]["profileLabel"], profile.name);
    assert_eq!(json["configOptions"], attached["config_options"]);
    assert_eq!(json["configOptions"][0]["id"], "mode");
    assert_eq!(json["configOptions"][0]["currentValue"], "plan");
    assert_eq!(
        installed_attachment_id(&f.handle, &created.session_id, "attachment after load").await,
        attachment_id
    );

    let changed = f
        .handle
        .set_session_config_option(crate::acp::protocol::SetSessionConfigOptionRequest::new(
            created.session_id.clone(),
            "mode",
            "review",
        ))
        .await
        .expect("change remote mode through ACP config option");
    assert_eq!(
        config_option_value(&changed.config_options, "mode").as_deref(),
        Some("review")
    );
    assert_eq!(
        config_option_value(&changed.config_options, "reasoning_effort").as_deref(),
        Some("high")
    );
    assert!(config_option_value(&changed.config_options, "model").is_some());
    assert_eq!(
        owner_ref.get_mode().await.expect("owner mode"),
        AgentMode::Review
    );

    let reloaded = f
        .handle
        .load_session(crate::acp::protocol::LoadSessionRequest::new(
            SessionId::from(created.session_id.clone()),
            std::path::PathBuf::new(),
        ))
        .await
        .expect("reload remote session");
    assert_eq!(
        config_option_value(
            reloaded
                .config_options
                .as_deref()
                .expect("remote config options"),
            "mode"
        )
        .as_deref(),
        Some("review")
    );
    assert_eq!(
        installed_attachment_id(&f.handle, &created.session_id, "attachment after reload").await,
        attachment_id
    );
    let reattached = ext_method_json(
        &f.handle,
        "querymt/remote/attachSession",
        serde_json::json!({ "node_id": node_id, "session_id": created.session_id }),
    )
    .await;
    assert_eq!(reattached["config_options"][0]["currentValue"], "review");

    // A fork keeps its source profile even after the owner's active default changes.
    let forked = f
        .handle
        .fork_session(crate::acp::protocol::ForkSessionRequest::new(
            created.session_id.clone(),
            std::path::PathBuf::new(),
        ))
        .await
        .expect("ACP fork routes to the source owner and defaults to the latest message");
    let load_fork = || {
        crate::acp::protocol::LoadSessionRequest::new(
            forked.session_id.clone(),
            std::path::PathBuf::new(),
        )
    };
    f.handle
        .load_session(load_fork())
        .await
        .expect("fork must load through its new remote bookmark");
    let fork_load = remote
        .handle
        .load_session(load_fork())
        .await
        .expect("fork must load directly on its owner");
    assert_eq!(
        config_option_value(&fork_load.config_options.unwrap(), "profile").as_deref(),
        Some("alpha")
    );
    assert!(
        owner_handle
            .registry
            .lock()
            .await
            .get(forked.session_id.0.as_ref())
            .is_some()
    );
    node_manager
        .ask(crate::agent::remote::StopRemoteSessionRuntime {
            session_id: forked.session_id.to_string(),
        })
        .await
        .unwrap();

    // Rebuild the owner's profile manager with a different active default. The
    // persisted binding must restore alpha, not silently switch this session to beta.
    f.handle.registry.lock().await.remove(&created.session_id);
    node_manager
        .ask(crate::agent::remote::StopRemoteSessionRuntime {
            session_id: created.session_id.clone(),
        })
        .await
        .unwrap();
    let mut restarted = RealStorageHandleFixture::new().await;
    restarted.storage = Arc::new(
        crate::session::sqlite_storage::SqliteStorage::connect(db_path)
            .await
            .unwrap(),
    );
    let (rebuilt, rebuilt_schedules) = crate::local_handle_with_schedules(Arc::new(
        AgentConfigBuilder::new(
            plugins.clone(),
            restarted.storage.clone(),
            LLMParams::new().provider("mock").model("raw-manager-model"),
        )
        .build(),
    ));
    restarted.handle = Arc::new(rebuilt);
    restarted.schedules = rebuilt_schedules;
    let restarted_profiles = Arc::new(ProfileRuntimeManager::with_infra_boxed(
        catalog,
        "beta",
        AgentInfra {
            plugin_registry: plugins,
            storage: Some(restarted.storage.clone()),
            session_mcp_attachment_source: None,
            event_fanout: None,
        },
    ));
    restarted.handle.set_profiles(restarted_profiles.clone());
    let (_, restarted_manager) = register_remote_node(mesh, &restarted, "owner").await;
    for lifecycle in [false, true] {
        if lifecycle {
            restarted_manager
                .ask(crate::agent::remote::ListRemoteSessionsWithLifecycle {
                    offset: None,
                    limit: None,
                    cwd: None,
                    scope: crate::session::projection::SessionScope::All,
                    lifecycle: Default::default(),
                })
                .await
                .expect("cold lifecycle listing");
        } else {
            restarted_manager
                .ask(crate::agent::remote::ListRemoteSessions {
                    offset: None,
                    limit: None,
                })
                .await
                .expect("cold listing");
        }
        assert!(
            restarted_profiles.materialized_runtimes().await.is_empty(),
            "listing persisted sessions must not build profile runtimes"
        );
    }
    let resumed = restarted_manager
        .ask(crate::agent::remote::ResumeRemoteSession {
            session_id: created.session_id.clone(),
        })
        .await
        .expect("mesh resumes the original owner profile after reopening storage");
    let runtime = restarted_profiles
        .runtime_for_profile("alpha")
        .await
        .unwrap();
    let restored_handle = runtime.agent().handle();
    let restored_actor = restored_handle
        .registry
        .lock()
        .await
        .local_actor_ref(&created.session_id)
        .cloned()
        .unwrap();
    let crate::agent::remote::node_manager::SessionHandoff::DirectRemote { session_ref } =
        resumed.handoff
    else {
        panic!("direct handoff");
    };
    // A peer addresses the session through its gateway: one gateway serves
    // the one actor, whether it came through the mesh or directly.
    assert_eq!(
        Some(session_ref.id()),
        restored_handle
            .session_gateway_id(&created.session_id)
            .await,
        "mesh and direct access must reuse one actor"
    );
    let loaded = restarted
        .handle
        .load_session(crate::acp::protocol::LoadSessionRequest::new(
            created.session_id.clone(),
            std::path::PathBuf::new(),
        ))
        .await
        .expect("direct reload with empty runtime caches");
    let options = loaded.config_options.unwrap();
    assert_eq!(
        config_option_value(&options, "profile").as_deref(),
        Some("alpha")
    );
    assert_eq!(
        config_option_value(&options, "model").as_deref(),
        Some("mock/owner-model")
    );
    assert_eq!(
        config_option_value(&options, "reasoning_effort").as_deref(),
        Some("high")
    );
    assert_eq!(
        config_option_value(&options, "mode").as_deref(),
        Some("review")
    );
    assert_eq!(
        restarted
            .storage
            .session_store()
            .get_history(&created.session_id)
            .await
            .unwrap()
            .len(),
        history_before.len(),
        "loading does not rerun the prompt or discard history"
    );
    assert_eq!(
        restored_handle
            .registry
            .lock()
            .await
            .local_actor_ref(&created.session_id)
            .unwrap()
            .id(),
        restored_actor.id()
    );
    restored_actor.kill();
    restored_actor.wait_for_shutdown().await;
    restarted_manager
        .ask(crate::agent::remote::ResumeRemoteSession {
            session_id: created.session_id.clone(),
        })
        .await
        .expect("dead profile-bound actor rematerializes in its owner runtime");
    let replacement = restored_handle
        .registry
        .lock()
        .await
        .local_actor_ref(&created.session_id)
        .cloned()
        .unwrap();
    assert!(replacement.is_alive());
    assert_ne!(replacement.id(), restored_actor.id());
    assert!(
        restarted
            .handle
            .registry
            .lock()
            .await
            .get(&created.session_id)
            .is_none(),
        "profile recovery must not populate the root registry"
    );
    let loaded = restarted
        .handle
        .load_session(crate::acp::protocol::LoadSessionRequest::new(
            created.session_id.clone(),
            std::path::PathBuf::new(),
        ))
        .await
        .unwrap();
    assert_eq!(
        config_option_value(&loaded.config_options.unwrap(), "profile").as_deref(),
        Some("alpha")
    );
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn test_acp_remote_listing_preserves_raw_offsets_across_filtered_pages() {
    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let f = RealStorageHandleFixture::new().await;
    f.handle.set_mesh(mesh.clone());
    let remote = RealStorageHandleFixture::new().await;
    let (node_id, manager) = register_remote_node(mesh, &remote, "listing-owner").await;
    let store = remote.handle.config.provider.history_store();
    for index in 0..25 {
        store
            .create_session(
                Some(format!("Session {index}")),
                Some(std::path::PathBuf::from("/remote/work")),
                None,
                None,
            )
            .await
            .expect("persist remote session");
    }
    let expected = manager
        .ask(crate::agent::remote::ListRemoteSessions {
            offset: Some(0),
            limit: Some(100),
        })
        .await
        .expect("owner list");
    let mut meta = crate::acp::protocol::Meta::new();
    meta.insert("remoteNodeIds".into(), serde_json::json!([node_id]));
    let mut cursor = None;
    let mut ids = Vec::new();
    for expected_size in [10, 10, 5] {
        let page = crate::api::AgentSessions::list_for_acp_with_runtime(
            &f.handle,
            f.storage.view_store().expect("view store"),
            crate::acp::protocol::ListSessionsRequest::new()
                .cwd("/remote/work")
                .meta(meta.clone())
                .cursor(cursor),
        )
        .await
        .expect("ACP remote page");
        assert_eq!(page.sessions.len(), expected_size);
        for session in &page.sessions {
            let id = session.session_id.to_string();
            assert!(matches!(
                f.handle
                    .config
                    .provider
                    .history_store()
                    .resolve_session_locations(std::slice::from_ref(&id))
                    .await
                    .expect("viewer location")
                    .get(&id),
                Some(crate::session::location::SessionLocation::NotFound)
            ));
            let fields = session.meta.as_ref().expect("live remote metadata");
            assert_eq!(fields["location"], "remote");
            assert_eq!(fields["nodeId"], node_id);
            assert_eq!(fields["connectionState"], "available");
            assert_eq!(fields["runtimeStatus"]["phase"], "unknown");
            assert_eq!(
                fields["runtimeStatus"]["observation"]["availability"],
                "unavailable"
            );
            for field in ["messageCount", "userMessageCount", "hasErrors"] {
                assert!(
                    !fields.contains_key(field),
                    "unbookmarked live row fabricated {field}"
                );
            }
        }
        ids.extend(
            page.sessions
                .into_iter()
                .map(|session| session.session_id.to_string()),
        );
        cursor = page.next_cursor;
        if ids.len() < 25 {
            assert_eq!(
                cursor.as_deref(),
                Some(format!("remote:0:{}:live", ids.len()).as_str())
            );
        }
    }
    assert_eq!(cursor, None);
    assert_eq!(
        ids,
        expected
            .sessions
            .iter()
            .map(|entry| entry.session_id.clone())
            .collect::<Vec<_>>()
    );

    // No matches must still advance a bounded raw page, not scan all history.
    let page = crate::api::AgentSessions::list_for_acp_with_runtime(
        &f.handle,
        f.storage.view_store().expect("view store"),
        crate::acp::protocol::ListSessionsRequest::new()
            .cwd("/missing")
            .meta(meta),
    )
    .await
    .expect("filtered remote page");
    assert!(page.sessions.is_empty());
    assert_eq!(page.next_cursor.as_deref(), Some("remote:0:10:live"));
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn test_acp_remote_cursor_restarts_when_peer_switches_between_bookmarks_and_live() {
    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let f = RealStorageHandleFixture::new().await;
    let remote = RealStorageHandleFixture::new().await;
    let (node_id, manager) = register_remote_node(mesh, &remote, "transition-owner").await;
    let store = remote.handle.config.provider.history_store();
    for _ in 0..25 {
        store
            .create_session(
                None,
                Some(std::path::PathBuf::from("/remote/work")),
                None,
                None,
            )
            .await
            .expect("remote session");
    }
    let owner_page = manager
        .ask(crate::agent::remote::ListRemoteSessions {
            offset: Some(0),
            limit: Some(100),
        })
        .await
        .expect("owner list");
    for entry in owner_page.sessions.iter().skip(13) {
        f.handle
            .config
            .provider
            .history_store()
            .save_remote_session_bookmark(&crate::session::store::RemoteSessionBookmark {
                session_id: entry.session_id.clone(),
                node_id: node_id.clone(),
                peer_label: "owner".into(),
                cwd: entry.cwd.clone(),
                created_at: entry.created_at,
                title: None,
                fork_origin: None,
            })
            .await
            .expect("bookmark subset");
    }
    let mut meta = crate::acp::protocol::Meta::new();
    meta.insert("remoteNodeIds".into(), serde_json::json!([node_id]));
    let request = |cursor: Option<String>| {
        crate::acp::protocol::ListSessionsRequest::new()
            .cwd("/remote/work")
            .meta(meta.clone())
            .cursor(cursor)
    };
    let offline = crate::api::AgentSessions::list_for_acp_with_runtime(
        &f.handle,
        f.storage.view_store().expect("view store"),
        request(None),
    )
    .await
    .expect("offline first page");
    assert_eq!(offline.sessions.len(), 10);
    assert_eq!(
        offline.next_cursor.as_deref(),
        Some("remote:0:10:bookmarks")
    );

    f.handle.set_mesh(mesh.clone());
    let online = crate::api::AgentSessions::list_for_acp_with_runtime(
        &f.handle,
        f.storage.view_store().expect("view store"),
        request(offline.next_cursor),
    )
    .await
    .expect("online restart");
    assert_eq!(
        online
            .sessions
            .iter()
            .map(|entry| entry.session_id.to_string())
            .collect::<Vec<_>>(),
        owner_page
            .sessions
            .iter()
            .take(10)
            .map(|entry| entry.session_id.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(online.next_cursor.as_deref(), Some("remote:0:10:live"));

    f.handle.clear_mesh();
    let offline_again = crate::api::AgentSessions::list_for_acp_with_runtime(
        &f.handle,
        f.storage.view_store().expect("view store"),
        request(online.next_cursor),
    )
    .await
    .expect("offline restart");
    assert_eq!(offline_again.sessions, offline.sessions);
    assert_eq!(
        offline_again.next_cursor.as_deref(),
        Some("remote:0:10:bookmarks")
    );
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn test_querymt_remote_create_session_without_attach_returns_structured_result() {
    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let f = RealStorageHandleFixture::new().await;
    f.handle.set_mesh(mesh.clone());

    let remote = RealStorageHandleFixture::new().await;
    let (node_id, _node_manager_ref) = register_remote_node(mesh, &remote, "peer-create").await;

    let created = ext_method_json(
        &f.handle,
        "querymt/remote/createSession",
        serde_json::json!({ "node_id": node_id, "cwd": "/tmp/work", "attach": false }),
    )
    .await;

    assert_eq!(created["node_id"], node_id);
    assert_eq!(created["attached"], false);
    assert!(created["session_id"].is_string());
    assert_eq!(created["config_options"], serde_json::json!([]));
    assert_eq!(created.get("snapshot"), None);
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn test_querymt_remote_dismiss_session_returns_structured_result() {
    use crate::session::store::RemoteSessionBookmark;
    let f = RealStorageHandleFixture::new().await;

    // This node holds a bookmark and a relayed copy of the session's events.
    f.storage
        .session_store()
        .save_remote_session_bookmark(&RemoteSessionBookmark {
            session_id: "remote-session-1".into(),
            node_id: "owner-node".into(),
            peer_label: "owner".into(),
            cwd: None,
            created_at: 1_700_000_000,
            title: None,
            fork_origin: None,
        })
        .await
        .unwrap();
    f.handle
        .config
        .event_sink
        .persist_durable_from_source(
            "remote-session-1",
            crate::events::AgentEventKind::RunStarted {
                run_id: "r1".into(),
                origin: "interactive".into(),
            },
            Some("owner".into()),
            "owner-node".into(),
            1,
            None,
        )
        .await
        .unwrap();
    let journal = f.storage.event_journal();
    assert_eq!(
        journal
            .load_session_stream("remote-session-1", None, None)
            .await
            .unwrap()
            .len(),
        1,
        "the relayed copy exists before the dismissal"
    );

    let dismissed = ext_method_json(
        &f.handle,
        "querymt/remote/dismissSession",
        serde_json::json!({ "session_id": "remote-session-1" }),
    )
    .await;

    assert_eq!(dismissed["success"], true);
    assert_eq!(dismissed["session_id"], "remote-session-1");

    // Dismissing removes this node's copy: the event stream is empty.
    assert!(
        journal
            .load_session_stream("remote-session-1", None, None)
            .await
            .unwrap()
            .is_empty(),
        "the dismissed session's event stream is empty"
    );
}

#[cfg(feature = "remote")]
async fn viewer_with_synced_history(
    session_id: &str,
    node_id: &str,
    count: i64,
) -> (RealStorageHandleFixture, Vec<crate::events::AgentEventKind>) {
    use crate::events::AgentEventKind;
    use crate::session::store::RemoteSessionBookmark;
    let viewer = RealStorageHandleFixture::new().await;
    viewer
        .storage
        .session_store()
        .save_remote_session_bookmark(&RemoteSessionBookmark {
            session_id: session_id.into(),
            node_id: node_id.into(),
            peer_label: "owner".into(),
            cwd: None,
            created_at: 1_700_000_000,
            title: None,
            fork_origin: None,
        })
        .await
        .unwrap();
    let sink = viewer.handle.config.event_sink.clone();
    let mut kinds = Vec::new();
    for seq in 1..=count {
        let kind = if seq % 2 == 1 {
            AgentEventKind::RunStarted {
                run_id: format!("r{seq}"),
                origin: "interactive".into(),
            }
        } else {
            AgentEventKind::PromptReceived {
                slash_command: None,
                content: format!("prompt {seq}"),
                message_id: None,
            }
        };
        kinds.push(kind.clone());
        sink.persist_durable_from_source(
            session_id,
            kind,
            Some("owner".into()),
            node_id.into(),
            seq,
            None,
        )
        .await
        .unwrap();
    }
    let state = sink.remote_sync(session_id, node_id);
    state.hydrate().await.unwrap();
    let _guard = state.lock_apply().await;
    state.mark_covered(1, count, count).await.unwrap();
    drop(_guard);
    (viewer, kinds)
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn remote_snapshot_matches_owner_history_in_owner_order() {
    let (viewer, kinds) = viewer_with_synced_history("rs-1", "node-x", 6).await;
    for window in [
        None,
        Some(crate::session::history_window::LoadWindow::default()),
    ] {
        let snapshot = viewer
            .handle
            .build_remote_attach_snapshot_with_budget(
                "rs-1",
                window,
                Ok(()),
                std::time::Duration::from_secs(5),
            )
            .await
            .unwrap();
        let events: Vec<crate::events::AgentEvent> =
            serde_json::from_value(snapshot["audit"]["events"].clone()).unwrap();
        assert_eq!(
            events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            (1..=6).collect::<Vec<_>>()
        );
        for (event, kind) in events.iter().zip(&kinds) {
            assert_eq!(
                serde_json::to_value(&event.kind).unwrap(),
                serde_json::to_value(kind).unwrap()
            );
        }
        assert!(snapshot["history"]["stale"].is_null());
    }
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn unreachable_owner_without_local_window_fails_retryably_without_partial_history() {
    let viewer = RealStorageHandleFixture::new().await;
    viewer
        .storage
        .session_store()
        .save_remote_session_bookmark(&crate::session::store::RemoteSessionBookmark {
            session_id: "rs-2".into(),
            node_id: "node-y".into(),
            peer_label: "owner".into(),
            cwd: None,
            created_at: 1_700_000_000,
            title: None,
            fork_origin: None,
        })
        .await
        .unwrap();
    let error = viewer
        .handle
        .build_remote_attach_snapshot_with_budget(
            "rs-2",
            Some(crate::session::history_window::LoadWindow::default()),
            Err(crate::error::AgentError::from_transport_failure(
                querymt_remote::RemoteTransportFailure::new(
                    querymt_remote::RemoteTransportFailureKind::DialFailure,
                    querymt_remote::DeliveryCertainty::NotDelivered,
                    "owner unreachable",
                ),
            )),
            std::time::Duration::from_secs(1),
        )
        .await
        .unwrap_err();
    let data = error.data.unwrap();
    assert_eq!(data["code"], "remote_transfer_failed");
    assert_eq!(data["retryable"], true);
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn unreachable_owner_with_local_window_serves_stale_snapshot() {
    let (viewer, _) = viewer_with_synced_history("rs-3", "node-z", 4).await;
    let snapshot = viewer
        .handle
        .build_remote_attach_snapshot_with_budget(
            "rs-3",
            Some(crate::session::history_window::LoadWindow::default()),
            Err(crate::error::AgentError::from_transport_failure(
                querymt_remote::RemoteTransportFailure::new(
                    querymt_remote::RemoteTransportFailureKind::DialFailure,
                    querymt_remote::DeliveryCertainty::NotDelivered,
                    "owner unreachable",
                ),
            )),
            std::time::Duration::from_secs(1),
        )
        .await
        .unwrap();
    assert_eq!(snapshot["history"]["stale"], true);
    assert_eq!(snapshot["audit"]["events"].as_array().unwrap().len(), 4);
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn confirmed_denial_cannot_fall_back_to_cached_history() {
    let (viewer, _) = viewer_with_synced_history("rs-denied", "node-z", 4).await;
    let error = viewer
        .handle
        .build_remote_attach_snapshot_with_budget(
            "rs-denied",
            Some(crate::session::history_window::LoadWindow::default()),
            Err(crate::error::AgentError::MeshAccessDenied),
            std::time::Duration::from_secs(1),
        )
        .await
        .expect_err("confirmed denial must not return a cached snapshot");
    assert_eq!(error.data.unwrap()["code"], "mesh_access_denied");

    // A separate ACP open has no mesh in this fixture. It must preserve the
    // owner's last refusal instead of reading the covered local window.
    let request = crate::acp::protocol::LoadSessionRequest::new(
        SessionId::from("rs-denied".to_string()),
        std::path::PathBuf::new(),
    );
    let error = viewer.handle.load_session(request).await.unwrap_err();
    assert_eq!(error.data.unwrap()["code"], "mesh_access_denied");
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn load_session_with_unreachable_owner_serves_the_local_window_as_stale() {
    // No mesh in this fixture: connecting to the owner fails outright.
    let (viewer, _) = viewer_with_synced_history("rs-5", "node-v", 4).await;
    let mut meta = serde_json::Map::new();
    meta.insert(
        querymt_agent_core::meta::QUERYMT_META_NAMESPACE.into(),
        serde_json::json!({ "loadWindow": {} }),
    );
    let request = crate::acp::protocol::LoadSessionRequest::new(
        SessionId::from("rs-5".to_string()),
        std::path::PathBuf::new(),
    )
    .meta(meta);
    let response = viewer.handle.load_session(request).await.unwrap();
    let snapshot = &response.meta.unwrap()["querymt/sessionLoadSnapshot.v1"];
    assert_eq!(snapshot["history"]["stale"], true);
    assert_eq!(snapshot["audit"]["events"].as_array().unwrap().len(), 4);
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn load_session_with_unreachable_owner_and_no_local_window_keeps_the_connect_error() {
    let viewer = RealStorageHandleFixture::new().await;
    viewer
        .storage
        .session_store()
        .save_remote_session_bookmark(&crate::session::store::RemoteSessionBookmark {
            session_id: "rs-6".into(),
            node_id: "node-u".into(),
            peer_label: "owner".into(),
            cwd: None,
            created_at: 1_700_000_000,
            title: None,
            fork_origin: None,
        })
        .await
        .unwrap();
    let request = crate::acp::protocol::LoadSessionRequest::new(
        SessionId::from("rs-6".to_string()),
        std::path::PathBuf::new(),
    );
    let error = viewer.handle.load_session(request).await.unwrap_err();
    assert_eq!(error.data.unwrap()["category"], "remote_session_connect");
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn exhausted_budget_still_serves_a_window_already_in_the_local_journal() {
    let (viewer, _) = viewer_with_synced_history("rs-4", "node-w", 4).await;
    let snapshot = viewer
        .handle
        .build_remote_attach_snapshot_with_budget(
            "rs-4",
            Some(crate::session::history_window::LoadWindow::default()),
            Ok(()),
            std::time::Duration::ZERO,
        )
        .await
        .unwrap();
    assert_eq!(snapshot["audit"]["events"].as_array().unwrap().len(), 4);
}

// ── Remote snapshot prompt blocks ─────────────────────────────────────────

/// An owner with `turns` stored prompts, each a text block plus an image of
/// `image_bytes` base64 bytes, and a viewer whose journal holds the owner's
/// events for them (`PromptReceived` carries only text). The owner's actor
/// is installed as the viewer's attachment.
#[cfg(feature = "remote")]
async fn owner_and_viewer_with_image_prompts(
    turns: usize,
    image_bytes: usize,
) -> (
    RealStorageHandleFixture,
    RealStorageHandleFixture,
    String,
    Vec<String>,
) {
    use crate::acp::protocol::{ContentBlock, ImageContent, TextContent};
    use crate::events::AgentEventKind;
    use crate::session::store::RemoteSessionBookmark;
    let owner = RealStorageHandleFixture::new().await;
    let store = owner.handle.config.provider.history_store();
    let session = store.create_session(None, None, None, None).await.unwrap();
    let session_id = session.public_id.clone();

    let viewer = RealStorageHandleFixture::new().await;
    let node_id = "node-owner";
    viewer
        .storage
        .session_store()
        .save_remote_session_bookmark(&RemoteSessionBookmark {
            session_id: session_id.clone(),
            node_id: node_id.into(),
            peer_label: "owner".into(),
            cwd: None,
            created_at: 1_700_000_000,
            title: None,
            fork_origin: None,
        })
        .await
        .unwrap();
    let sink = viewer.handle.config.event_sink.clone();
    let image = "A".repeat(image_bytes.max(4));
    let mut message_ids = Vec::new();
    let mut seq = 0i64;
    for turn in 0..turns {
        let message_id = format!("prompt-msg-{turn}");
        store
            .add_message(
                &session_id,
                crate::model::AgentMessage {
                    id: message_id.clone(),
                    session_id: session_id.clone(),
                    role: querymt::chat::ChatRole::User,
                    parts: vec![crate::model::MessagePart::Prompt {
                        blocks: vec![
                            ContentBlock::Text(TextContent::new(format!("look {turn}"))),
                            ContentBlock::Image(ImageContent::new(image.clone(), "image/png")),
                        ],
                    }],
                    created_at: 1_700_000_100 + turn as i64,
                    parent_message_id: None,
                    source_provider: None,
                    source_model: None,
                },
            )
            .await
            .unwrap();
        for kind in [
            AgentEventKind::RunStarted {
                run_id: format!("r{turn}"),
                origin: "interactive".into(),
            },
            AgentEventKind::PromptReceived {
                slash_command: None,
                content: format!("look {turn}\n\n[Image: image/png]"),
                message_id: Some(message_id.clone()),
            },
        ] {
            seq += 1;
            sink.persist_durable_from_source(
                &session_id,
                kind,
                Some("owner".into()),
                node_id.into(),
                seq,
                None,
            )
            .await
            .unwrap();
        }
        message_ids.push(message_id);
    }
    let state = sink.remote_sync(&session_id, node_id);
    state.hydrate().await.unwrap();
    let guard = state.lock_apply().await;
    state.mark_covered(1, seq, seq).await.unwrap();
    drop(guard);

    let runtime = crate::agent::core::SessionRuntime::new(
        None,
        std::collections::HashMap::new(),
        crate::agent::core::McpToolState::empty(),
    );
    let actor = SessionActor::spawn(SessionActor::new(
        owner.handle.config.clone(),
        session_id.clone(),
        runtime,
    ));
    actor.wait_for_startup().await;
    viewer.handle.registry.lock().await.insert(
        session_id.clone(),
        std::sync::Arc::new(
            querymt_agent_kernel::agent::local_session::LocalSession::new(
                session_id.clone(),
                actor,
                owner.handle.config.clone(),
            ),
        ),
    );
    (owner, viewer, session_id, message_ids)
}

#[cfg(feature = "remote")]
fn assert_image_prompt(snapshot: &serde_json::Value, message_id: &str) {
    let prompts = snapshot["userPrompts"].as_array().expect("userPrompts");
    let record = prompts
        .iter()
        .find(|record| record["messageId"] == message_id)
        .unwrap_or_else(|| panic!("prompt {message_id} missing from {prompts:?}"));
    assert_eq!(record["blocks"][0]["type"], "text");
    assert_eq!(record["blocks"][1]["type"], "image");
    assert_eq!(record["blocks"][1]["mimeType"], "image/png");
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn remote_snapshot_contains_structured_prompt_blocks_from_owner() {
    let (_owner, viewer, session_id, ids) = owner_and_viewer_with_image_prompts(1, 4).await;
    for window in [
        None,
        Some(crate::session::history_window::LoadWindow::default()),
    ] {
        let snapshot = viewer
            .handle
            .build_remote_attach_snapshot_with_budget(
                &session_id,
                window,
                Ok(()),
                std::time::Duration::from_secs(5),
            )
            .await
            .unwrap();
        assert_image_prompt(&snapshot, &ids[0]);
        let prompt = &snapshot["userPrompts"][0]["blocks"][1];
        assert_eq!(prompt["data"], "AAAA");
    }
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn unreachable_owner_loads_with_text_only_prompts() {
    let (_owner, viewer, session_id, _) = owner_and_viewer_with_image_prompts(1, 4).await;
    viewer.handle.registry.lock().await.remove(&session_id);
    // Owner unreachable: no mesh in this fixture, so connecting fails and the
    // local window is served as stale.
    let mut meta = serde_json::Map::new();
    meta.insert(
        querymt_agent_core::meta::QUERYMT_META_NAMESPACE.into(),
        serde_json::json!({ "loadWindow": {} }),
    );
    let response = viewer
        .handle
        .load_session(
            crate::acp::protocol::LoadSessionRequest::new(
                SessionId::from(session_id.clone()),
                std::path::PathBuf::new(),
            )
            .meta(meta),
        )
        .await
        .expect("load must not fail because prompt blocks are unavailable");
    let snapshot = &response.meta.unwrap()["querymt/sessionLoadSnapshot.v1"];
    assert_eq!(snapshot["history"]["stale"], true);
    assert!(
        snapshot["userPrompts"]
            .as_array()
            .is_none_or(|prompts| prompts.is_empty()),
        "{}",
        snapshot["userPrompts"]
    );
    let events = snapshot["audit"]["events"].as_array().unwrap();
    assert!(
        events.iter().any(|event| {
            event["kind"]["type"] == "prompt_received"
                && event["kind"]["data"]["content"]
                    .as_str()
                    .is_some_and(|text| text.starts_with("look 0"))
        }),
        "{events:?}"
    );
}

#[cfg(feature = "remote")]
#[tokio::test]
async fn prompt_attachments_do_not_count_toward_the_window_byte_budget() {
    // Three small turns fit the 16 KiB budget; their 64 KiB images would not.
    let (_owner, viewer, session_id, ids) = owner_and_viewer_with_image_prompts(3, 64 * 1024).await;
    let window = crate::session::history_window::LoadWindow {
        max_turns: 20,
        max_bytes: 16 * 1024,
        truncate_bytes: 1024,
    };
    let snapshot = viewer
        .handle
        .build_remote_attach_snapshot_with_budget(
            &session_id,
            Some(window),
            Ok(()),
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(snapshot["audit"]["events"].as_array().unwrap().len(), 6);
    assert_eq!(snapshot["history"]["complete"], true);
    for id in &ids {
        assert_image_prompt(&snapshot, id);
    }
    // Not truncated either.
    assert_eq!(
        snapshot["userPrompts"][0]["blocks"][1]["data"]
            .as_str()
            .unwrap()
            .len(),
        64 * 1024
    );
}

/// `session/fork` on a viewer of a session another node owns: the owner forks
/// (so the fork is remote, on the owner), the viewer bookmarks it, and the
/// target rules are the local ones.
#[cfg(feature = "remote")]
#[tokio::test]
async fn session_fork_of_a_remote_hosted_source_is_forked_by_the_owner() {
    use crate::send_agent::SendAgent as _;

    let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
    let viewer = RealStorageHandleFixture::new().await;
    viewer.handle.set_mesh(mesh.clone());
    let owner = RealStorageHandleFixture::new().await;
    let (node_id, node_manager) = register_remote_node(mesh, &owner, "owner").await;

    // The owner holds two sessions with their own histories.
    let mut sessions = Vec::new();
    for name in ["a", "b"] {
        let created = node_manager
            .ask(crate::agent::remote::CreateRemoteSession { cwd: None })
            .await
            .expect("create owner session");
        for n in 1..=3 {
            owner
                .storage
                .session_store()
                .add_message(
                    &created.session_id,
                    crate::model::AgentMessage {
                        id: format!("{name}-{n}"),
                        session_id: created.session_id.clone(),
                        role: querymt::chat::ChatRole::User,
                        parts: vec![crate::model::MessagePart::Text {
                            content: format!("{name} message {n}"),
                        }],
                        created_at: time::OffsetDateTime::now_utc().unix_timestamp() + n,
                        parent_message_id: None,
                        source_provider: None,
                        source_model: None,
                    },
                )
                .await
                .expect("seed owner history");
        }
        sessions.push(created.session_id);
    }
    let a = sessions[0].clone();
    // The viewer follows session `a` (bookmark only; no local session row).
    ext_method_json(
        &viewer.handle,
        "querymt/remote/attachSession",
        serde_json::json!({ "node_id": node_id, "session_id": a }),
    )
    .await;

    let fork_request = |cursor: Option<&str>, hint: Option<&str>| {
        let mut req = crate::acp::protocol::ForkSessionRequest::new(
            SessionId::from(a.clone()),
            std::path::PathBuf::from("/tmp"),
        );
        if let Some(cursor) = cursor {
            req.cursor_id = Some(cursor.to_owned().into());
        }
        if let Some(hint) = hint {
            let mut meta = serde_json::Map::new();
            meta.insert("querymt".into(), serde_json::json!({ "message_id": hint }));
            req = req.meta(meta);
        }
        req
    };
    let owner_sessions = || async {
        owner
            .storage
            .session_store()
            .list_sessions()
            .await
            .unwrap()
            .len()
    };
    let bookmarks = || async {
        viewer
            .storage
            .session_store()
            .list_remote_session_bookmarks()
            .await
            .unwrap()
            .len()
    };

    // A forkable cursor forks at that message, on the owner, and the viewer
    // bookmarks the fork instead of holding a local session.
    let (sessions_before, bookmarks_before) = (owner_sessions().await, bookmarks().await);
    let forked = viewer
        .handle
        .fork_session(fork_request(Some("m:a-2"), None))
        .await
        .expect("fork at a cursor of a remote-hosted session");
    let fork_id = forked.session_id.to_string();
    assert_eq!(owner_sessions().await, sessions_before + 1);
    assert_eq!(
        owner
            .storage
            .session_store()
            .get_history(&fork_id)
            .await
            .unwrap()
            .len(),
        2,
        "through a-2 and nothing after it, as a local fork"
    );
    assert_eq!(bookmarks().await, bookmarks_before + 1);
    let fork_bookmark = viewer
        .storage
        .session_store()
        .get_remote_session_bookmark(&fork_id)
        .await
        .unwrap()
        .expect("the viewer bookmarks the fork");
    assert_eq!(fork_bookmark.node_id, node_id);
    assert_eq!(
        fork_bookmark.fork_origin,
        Some(crate::session::domain::ForkOrigin::User),
        "a user fork is recorded as one"
    );
    let owner_fork = owner
        .storage
        .session_store()
        .get_session(&fork_id)
        .await
        .unwrap()
        .expect("the fork exists on the owner");
    assert_eq!(
        Some(fork_bookmark.created_at),
        owner_fork.created_at.map(|ts| ts.unix_timestamp()),
        "the bookmark carries the owner's creation time"
    );
    assert!(
        viewer
            .storage
            .session_store()
            .get_session(&fork_id)
            .await
            .unwrap()
            .is_none(),
        "the fork lives on the owner"
    );

    // The message-id hint still works, with the same boundary rule.
    let hinted = viewer
        .handle
        .fork_session(fork_request(None, Some("a-1")))
        .await
        .expect("fork at the hint");
    assert_eq!(
        owner
            .storage
            .session_store()
            .get_history(&hinted.session_id.to_string())
            .await
            .unwrap()
            .len(),
        1
    );
    // A cursor takes precedence over the hint.
    let both = viewer
        .handle
        .fork_session(fork_request(Some("m:a-3"), Some("a-1")))
        .await
        .expect("fork with both");
    assert_eq!(
        owner
            .storage
            .session_store()
            .get_history(&both.session_id.to_string())
            .await
            .unwrap()
            .len(),
        3
    );

    // Invalid targets are `-32602`, create nothing on either node and never
    // fall back to forking the whole session.
    let (sessions_before, bookmarks_before) = (owner_sessions().await, bookmarks().await);
    for (label, request) in [
        ("unknown cursor", fork_request(Some("m:never"), None)),
        ("undecodable cursor", fork_request(Some("x:a-1"), None)),
        ("non-forkable cursor", fork_request(Some("c:call-1"), None)),
        (
            "another session's cursor",
            fork_request(Some("m:b-1"), None),
        ),
        ("another session's hint", fork_request(None, Some("b-1"))),
    ] {
        let error = viewer.handle.fork_session(request).await.expect_err(label);
        assert_eq!(
            error.code,
            agent_client_protocol::ErrorCode::new(-32602),
            "{label}: {error:?}"
        );
    }
    assert_eq!(owner_sessions().await, sessions_before, "no owner fork");
    assert_eq!(bookmarks().await, bookmarks_before, "no viewer bookmark");

    // Workspace options do not travel over the mesh. They are refused rather
    // than dropped, which would silently turn an isolated fork into a shared
    // one, and nothing is created on either node.
    for (label, workspace) in [
        (
            "isolation request",
            serde_json::json!({ "execution": "worktree" }),
        ),
        (
            "explicit local options",
            serde_json::json!({ "execution": "local" }),
        ),
    ] {
        let mut request = fork_request(Some("m:a-2"), None);
        let mut meta = serde_json::Map::new();
        meta.insert(
            "querymt".into(),
            serde_json::json!({ "sessionWorkspace": workspace }),
        );
        request = request.meta(meta);
        let error = viewer.handle.fork_session(request).await.expect_err(label);
        assert_eq!(
            error.code,
            agent_client_protocol::ErrorCode::new(-32602),
            "{label}: {error:?}"
        );
        assert_eq!(
            error.data.as_ref().and_then(|data| data.get("code")),
            Some(&serde_json::json!("remote_fork_workspace_options")),
            "{label}: {error:?}"
        );
    }
    // A malformed option keeps the validation error a local fork reports.
    let mut request = fork_request(Some("m:a-2"), None);
    let mut meta = serde_json::Map::new();
    meta.insert(
        "querymt".into(),
        serde_json::json!({ "sessionWorkspace": { "execution": 7 } }),
    );
    request = request.meta(meta);
    let error = viewer
        .handle
        .fork_session(request)
        .await
        .expect_err("malformed options");
    assert_eq!(error.code, agent_client_protocol::ErrorCode::new(-32602));
    assert_eq!(
        error.data.as_ref().and_then(|data| data.get("code")),
        Some(&serde_json::json!("invalid_options")),
        "{error:?}"
    );
    assert_eq!(owner_sessions().await, sessions_before, "no owner fork");
    assert_eq!(bookmarks().await, bookmarks_before, "no viewer bookmark");
}

/// The generation of the attachment the mesh installed for `session_id`.
#[cfg(feature = "remote")]
async fn installed_attachment_id(handle: &AgentRuntime, session_id: &str, what: &str) -> u64 {
    handle
        .ports()
        .endpoint_resolver()
        .expect("the mesh resolves endpoints")
        .installed(handle, session_id)
        .await
        .expect(what)
        .attachment_id
}

// ── what the owner answers a peer's delegate-model requests (task 7.9) ─────

#[cfg(feature = "remote")]
mod peer_delegate_models {
    use super::*;
    use crate::agent::remote::node_manager::{
        CreateRemoteSessionWithProfile, GetRemoteDelegateModels, SetRemoteDelegateModel,
    };
    use crate::control::delegate_models::{
        DelegateAssignmentsInfo, DelegateModelsRequest, OptionalNullable, RequiredNullable,
        SetDelegateModelRequest, SetDelegateModelResponse,
    };

    type Node = kameo::actor::ActorRef<RemoteNodeManager>;

    fn show(error: &agent_client_protocol::Error) -> serde_json::Value {
        serde_json::to_value(error).expect("an ACP error serializes")
    }

    async fn read(
        node: &Node,
        session_id: &str,
    ) -> Result<DelegateAssignmentsInfo, agent_client_protocol::Error> {
        node.ask(GetRemoteDelegateModels(DelegateModelsRequest {
            session_id: session_id.to_string(),
        }))
        .await
        .map_err(|error| match error {
            kameo::error::SendError::HandlerError(error) => error,
            other => panic!("the node manager did not answer: {other:?}"),
        })
    }

    async fn write(
        node: &Node,
        session_id: &str,
        agent_id: &str,
        model_id: Option<&str>,
        node_id: Option<&str>,
    ) -> Result<SetDelegateModelResponse, agent_client_protocol::Error> {
        node.ask(SetRemoteDelegateModel(SetDelegateModelRequest {
            session_id: session_id.to_string(),
            agent_id: agent_id.to_string(),
            model_id: RequiredNullable(model_id.map(str::to_string)),
            node_id: node_id.map(str::to_string),
            reasoning_effort: OptionalNullable::Missing,
            expected_revision: None,
        }))
        .await
        .map_err(|error| match error {
            kameo::error::SendError::HandlerError(error) => error,
            other => panic!("the node manager did not answer: {other:?}"),
        })
    }

    /// An owner with the profiles `alpha` (active) and `cdr` (two delegates,
    /// `coder` and `reviewer`), in a mesh, and its node manager.
    async fn owner() -> (RealStorageHandleFixture, tempfile::TempDir, String, Node) {
        let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
        let (fixture, dir) = owner_profiles_fixture("alpha").await;
        let (node_id, node) = register_remote_node(mesh, &fixture, "owner").await;
        (fixture, dir, node_id, node)
    }

    async fn session_of(node: &Node, profile_id: &str) -> String {
        node.ask(CreateRemoteSessionWithProfile {
            cwd: None,
            profile_id: profile_id.to_string(),
        })
        .await
        .expect("create the owner session")
        .session_id
    }

    fn invalid(data: serde_json::Value) -> serde_json::Value {
        serde_json::json!({ "code": -32602, "message": "Invalid params", "data": data })
    }

    /// The node manager's answer for a session that is neither in its store
    /// nor bound to a profile: it is checked before the request is read.
    fn not_owned(session_id: &str) -> serde_json::Value {
        serde_json::json!({
            "code": -32002,
            "message": "Session not found on its mesh owner",
            "data": { "sessionId": session_id }
        })
    }

    async fn bind(owner: &RealStorageHandleFixture, session_id: &str, agent_id: Option<&str>) {
        let profiles = owner.handle.profiles().unwrap();
        let mut binding = profiles
            .runtime_for_profile("cdr")
            .await
            .unwrap()
            .session_binding();
        binding.agent_id = agent_id.map(str::to_string);
        profiles
            .set_session_binding(session_id, binding)
            .await
            .unwrap();
    }

    async fn bookmark(owner: &RealStorageHandleFixture, session_id: &str, node_id: &str) {
        owner
            .storage
            .session_store()
            .save_remote_session_bookmark(
                &querymt_agent_core::session::store::RemoteSessionBookmark {
                    session_id: session_id.to_string(),
                    node_id: node_id.to_string(),
                    peer_label: "elsewhere".to_string(),
                    cwd: None,
                    created_at: 1,
                    title: None,
                    fork_origin: None,
                },
            )
            .await
            .unwrap();
    }

    /// One success each: the read answer, the write answer, and the owner's
    /// own node id in a write (it names this node, so the model is local).
    #[tokio::test]
    async fn the_owner_answers_a_peers_read_and_write() {
        let (_owner, _dir, node_id, node) = owner().await;
        let session = session_of(&node, "cdr").await;

        let info = read(&node, &session).await.expect("read");
        assert_eq!(
            serde_json::to_value(&info).unwrap(),
            serde_json::json!({
                "version": 1,
                "reasoning_effort_supported": true,
                "session_id": session,
                "profile_id": "cdr",
                "revision": 0,
                "durable": true,
                "editable": true,
                "assignments": [
                    {
                        "agent_id": "coder", "name": "coder", "description": "Writes code",
                        "model": null, "source": "profile_default",
                        "configured_default_model_id": "mock/mock-model",
                        "reasoning_effort": null
                    },
                    {
                        "agent_id": "reviewer", "name": "reviewer", "description": "Reviews changes",
                        "model": null, "source": "profile_default",
                        "configured_default_model_id": "mock/mock-model",
                        "reasoning_effort": null
                    }
                ],
                "orphaned_overrides": []
            })
        );

        // The owner's own node id is no remote node: the override is local.
        let set = write(
            &node,
            &session,
            "coder",
            Some("mock/mock-model"),
            Some(&node_id),
        )
        .await
        .expect("write");
        assert_eq!(
            serde_json::to_value(&set).unwrap(),
            serde_json::json!({
                "version": 1,
                "reasoning_effort_supported": true,
                "session_id": session,
                "agent_id": "coder",
                "model": { "model_id": "mock/mock-model" },
                "reasoning_effort": null,
                "revision": 1,
                "durable": true
            })
        );
        let after = read(&node, &session).await.expect("read again");
        let after = serde_json::to_value(&after).unwrap();
        assert_eq!(after["revision"], 1);
        assert_eq!(after["assignments"][0]["source"], "override");
        assert_eq!(
            after["assignments"][0]["model"],
            serde_json::json!({ "model_id": "mock/mock-model" })
        );
    }

    /// Each refusal of an owner that has profiles, with its exact answer.
    #[tokio::test]
    async fn the_owner_refuses_a_peers_requests_with_these_answers() {
        let (owner, _dir, _node_id, node) = owner().await;
        let session = session_of(&node, "cdr").await;

        // Neither stored nor bound to a profile: not owned here.
        assert_eq!(
            show(&read(&node, "ghost").await.unwrap_err()),
            not_owned("ghost")
        );
        assert_eq!(
            show(
                &write(&node, "ghost", "coder", Some("x/y"), None)
                    .await
                    .unwrap_err()
            ),
            not_owned("ghost")
        );
        // Empty ids.
        assert_eq!(
            show(&read(&node, " ").await.unwrap_err()),
            invalid(serde_json::json!("session_id must be nonempty"))
        );
        assert_eq!(
            show(
                &write(&node, " ", "coder", Some("x/y"), None)
                    .await
                    .unwrap_err()
            ),
            invalid(serde_json::json!({
                "message": "session_id and agent_id must be non-empty strings"
            }))
        );
        // Bound, but the owner has no such session.
        bind(&owner, "bound-ghost", None).await;
        assert_eq!(
            show(&read(&node, "bound-ghost").await.unwrap_err()),
            invalid(serde_json::json!("unknown session"))
        );
        assert_eq!(
            show(
                &write(&node, "bound-ghost", "coder", Some("x/y"), None)
                    .await
                    .unwrap_err()
            ),
            invalid(serde_json::json!("unknown session for bound profile"))
        );
        // An agent the profile does not have, a node it does not know, and a
        // node with no model.
        assert_eq!(
            show(
                &write(&node, &session, "nope", Some("x/y"), None)
                    .await
                    .unwrap_err()
            ),
            invalid(serde_json::json!({
                "message": "unknown delegate agent", "sessionId": session,
                "agentId": "nope", "profileId": "cdr"
            }))
        );
        assert_eq!(
            show(
                &write(
                    &node,
                    &session,
                    "coder",
                    Some("mock/mock-model"),
                    Some("other")
                )
                .await
                .unwrap_err()
            ),
            invalid(serde_json::json!({
                "message": "unknown model or provider node",
                "modelId": "mock/mock-model", "nodeId": "other"
            }))
        );
        assert_eq!(
            show(
                &write(&node, &session, "coder", None, Some("other"))
                    .await
                    .unwrap_err()
            ),
            invalid(serde_json::json!({
                "message": "node_id cannot be set when model_id is null"
            }))
        );
    }

    /// A model source that lists one model of a peer node.
    struct PeerModel;

    #[async_trait::async_trait]
    impl querymt_agent_kernel::extension::ModelSource for PeerModel {
        fn epoch(&self) -> u64 {
            0
        }
        fn withdrawals(&self) -> u64 {
            0
        }
        fn force_refresh(&self) {}
        async fn refresh(
            &self,
            _: querymt_agent_kernel::extension::RefreshBudget,
        ) -> Option<querymt_agent_kernel::extension::SourceRefresh> {
            let mut model =
                querymt_agent_protocol_types::models::ModelEntry::catalog("peer", "big");
            model.node_id = Some("peer-node".to_string());
            Some(querymt_agent_kernel::extension::SourceRefresh::of(
                0,
                vec![model],
            ))
        }
    }

    /// DEV-133 point 2: the delegate-model check accepts a model that a
    /// peer node lists, and refuses the same model on a node nobody lists.
    #[tokio::test]
    async fn the_delegate_model_check_accepts_a_model_of_a_peer_node() {
        let (owner, _dir, _node_id, node) = owner().await;
        let session = session_of(&node, "cdr").await;
        let runtime = owner
            .handle
            .profiles()
            .unwrap()
            .runtime_for_profile("cdr")
            .await
            .unwrap();
        querymt_agent_providers::model_inventory::ModelInventory::of(&runtime.handle())
            .expect("the profile runtime has the models extension")
            .add_source(std::sync::Arc::new(PeerModel));

        let set = write(
            &node,
            &session,
            "coder",
            Some("peer/big"),
            Some("peer-node"),
        )
        .await
        .expect("a model of a listed peer node is accepted");
        assert_eq!(
            serde_json::to_value(&set).unwrap()["model"],
            serde_json::json!({ "model_id": "peer/big", "node_id": "peer-node" })
        );
        assert_eq!(
            show(
                &write(
                    &node,
                    &session,
                    "coder",
                    Some("peer/big"),
                    Some("other-node")
                )
                .await
                .unwrap_err()
            ),
            invalid(serde_json::json!({
                "message": "unknown model or provider node",
                "modelId": "peer/big", "nodeId": "other-node"
            }))
        );
    }

    /// DEV-133 point 2: with an empty inventory the check enumerates the
    /// local models (`models_or_enumerate_local`): a local model that is not the
    /// delegate's configured one is accepted, an unlisted one is refused.
    /// Here the inventory's waited refresh and the port's enumerate fallback
    /// list the same models, so this fails only when both are broken; the
    /// fallback alone is pinned by querymt-agent-providers' `ext_models::tests::
    /// models_or_enumerate_local_enumerates_the_local_models_when_the_inventory_is_empty`.
    #[tokio::test]
    async fn the_delegate_model_check_enumerates_local_models_when_the_inventory_is_empty() {
        let (owner, dir, _node_id, node) = owner().await;
        write_profile(
            dir.path(),
            "cdr2.toml",
            &QUORUM_PROFILE_TOML
                .replace("\"test\"", "\"mock\"")
                .replace("\"test-model\"", "\"configured-model\""),
        );
        let session = session_of(&node, "cdr2").await;
        let runtime = owner
            .handle
            .profiles()
            .unwrap()
            .runtime_for_profile("cdr2")
            .await
            .unwrap();
        let inventory =
            querymt_agent_providers::model_inventory::ModelInventory::of(&runtime.handle())
                .expect("the profile runtime has the models extension");
        assert!(
            inventory.get_all_models().await.is_empty(),
            "the inventory starts empty"
        );

        let set = write(&node, &session, "coder", Some("mock/mock-model"), None)
            .await
            .expect("a listed local model is accepted");
        assert_eq!(
            serde_json::to_value(&set).unwrap()["model"],
            serde_json::json!({ "model_id": "mock/mock-model" })
        );
        assert_eq!(
            show(
                &write(&node, &session, "coder", Some("mock/unlisted"), None)
                    .await
                    .unwrap_err()
            ),
            invalid(serde_json::json!({
                "message": "unknown model or provider node",
                "modelId": "mock/unlisted", "nodeId": null
            }))
        );
    }

    /// The session of a delegate is read-only here: a read lists no agent, a
    /// write is refused.
    #[tokio::test]
    async fn the_owner_answers_for_the_session_of_a_delegate() {
        let (owner, _dir, _node_id, node) = owner().await;
        let session = session_of(&node, "cdr").await;
        bind(&owner, &session, Some("coder")).await;

        let info = serde_json::to_value(read(&node, &session).await.expect("read")).unwrap();
        assert_eq!(info["editable"], false);
        assert_eq!(info["assignments"], serde_json::json!([]));
        assert_eq!(
            show(
                &write(&node, &session, "coder", Some("mock/mock-model"), None)
                    .await
                    .unwrap_err()
            ),
            invalid(serde_json::json!(
                "Configure delegate models on their parent session"
            ))
        );
    }

    /// An owner without a profile manager.
    #[tokio::test]
    async fn an_owner_without_profiles_refuses_with_these_answers() {
        let mesh = crate::agent::remote::test_helpers::fixtures::get_test_mesh().await;
        let owner = RealStorageHandleFixture::new().await;
        let (_node_id, node) = register_remote_node(mesh, &owner, "plain-owner").await;
        // A session the owner neither stores nor binds is not owned here.
        assert_eq!(
            show(&read(&node, "any").await.unwrap_err()),
            not_owned("any")
        );
        assert_eq!(
            show(
                &write(&node, "any", "coder", Some("x/y"), None)
                    .await
                    .unwrap_err()
            ),
            not_owned("any")
        );
        // Empty ids pass the ownership check and reach the request handler,
        // which refuses them because profiles are not configured.
        assert_eq!(
            show(&read(&node, "").await.unwrap_err()),
            serde_json::json!({ "code": -32602, "message": "Invalid params" })
        );
        assert_eq!(
            show(&write(&node, "", "", Some("x/y"), None).await.unwrap_err()),
            invalid(serde_json::json!({ "message": "profiles are not configured" }))
        );
    }

    /// The owner answers a peer from its own binding and store. It does not
    /// forward the request, and a bookmark of the session (alone, or next to
    /// the owner's row) changes nothing: no call to the other node and no
    /// "session location conflict".
    #[tokio::test]
    async fn a_bookmark_of_the_session_changes_no_answer() {
        let (owner, _dir, _node_id, node) = owner().await;
        let session = session_of(&node, "cdr").await;
        let before = serde_json::to_value(read(&node, &session).await.expect("read")).unwrap();

        // A bookmark and the owner's row: the location is a conflict.
        bookmark(&owner, &session, "12D3KooWsomeoneelse").await;
        let with_row = serde_json::to_value(read(&node, &session).await.expect("read")).unwrap();
        assert_eq!(with_row, before);
        let set = write(&node, &session, "coder", Some("mock/mock-model"), None)
            .await
            .expect("write next to a bookmark");
        assert_eq!(set.agent_id, "coder");

        // A bookmark and no row: the session is remote for this node.
        bind(&owner, "bookmarked-only", None).await;
        bookmark(&owner, "bookmarked-only", "12D3KooWsomeoneelse").await;
        assert_eq!(
            show(&read(&node, "bookmarked-only").await.unwrap_err()),
            invalid(serde_json::json!("unknown session"))
        );
        assert_eq!(
            show(
                &write(&node, "bookmarked-only", "coder", Some("x/y"), None)
                    .await
                    .unwrap_err()
            ),
            invalid(serde_json::json!("unknown session for bound profile"))
        );
    }
}
