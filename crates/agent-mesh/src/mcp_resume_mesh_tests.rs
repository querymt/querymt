//! `session/resume` of a session another node hosts (task 6.6), over the
//! shared test mesh; the rig is `querymt_agent_kernel::agent::handle::mcp_resume_tests`.

use std::sync::Arc;

use querymt_agent_kernel::send_agent::SendAgent as _;

use querymt_agent_core::protocol::ResumeSessionResponse;
use querymt_agent_kernel::agent::handle::mcp_resume_tests::{skipped, tools_request};
use querymt_agent_kernel::test_utils::mcp_resume_rig::{Rig, pids, stdio};

use crate::RemoteNodeManager;
use crate::handle::remote_mesh::RemoteMeshExt as _;
use crate::scope::{MeshScopeId, scoped_node_manager_for_peer};
use kameo::actor::Spawn;

/// A viewer attached to a session another node (a second handle on the
/// shared test mesh) owns, so that the viewer holds its bookmark.
/// Returns the viewer, the owner and the session id.
async fn attached_remote_session() -> (Rig, Rig, String) {
    let mesh = crate::test_helpers::fixtures::get_test_mesh().await;
    let viewer = Rig::new_with_handle(&[], crate::extension::handle_with_mesh).await;
    viewer.handle.set_mesh(mesh.clone());
    let owner = Rig::new_with_handle(&[], crate::extension::handle_with_mesh).await;
    // The owner is in the mesh, so its sessions are served through gateways.
    owner.handle.set_mesh(mesh.clone());

    let peer_id = *mesh.peer_id();
    let manager = RemoteNodeManager::spawn(
        RemoteNodeManager::new(
            owner.config.clone(),
            owner.handle.registry.clone(),
            std::sync::Arc::new(querymt_agent_kernel::agent::SessionMaterializer::new(
                owner.config.clone(),
            )),
            Some(mesh.clone()),
            owner.handle.ports().schedule_control().cloned(),
        )
        .with_session_hosts(owner.handle.ports().session_hosts())
        .with_profile_host(owner.handle.ports().profile_host().cloned())
        .with_node_name("owner".to_string()),
    );
    crate::test_helpers::fixtures::route_node_manager(mesh, &manager);
    mesh.register_actor(
        manager.clone(),
        scoped_node_manager_for_peer(&MeshScopeId::lan_default(), &peer_id),
    )
    .await;
    let created = manager
        .ask(crate::CreateRemoteSession { cwd: None })
        .await
        .expect("create the owner's session");

    let params = serde_json::json!({
        "node_id": peer_id.to_string(),
        "session_id": created.session_id,
    });
    viewer
        .handle
        .ext_method(querymt_agent_core::protocol::ExtRequest::new(
            "querymt/remote/attachSession",
            Arc::from(serde_json::value::RawValue::from_string(params.to_string()).unwrap()),
        ))
        .await
        .expect("attach the remote session");
    (viewer, owner, created.session_id)
}

/// Remote-hosted session: the resume succeeds, the session keeps running
/// on its node without `docs`, and `docs` is reported as unsupported.
#[cfg(unix)]
#[tokio::test]
async fn remote_hosted_session() {
    let (viewer, owner, session) = attached_remote_session().await;

    let response = viewer
        .resume(&session, vec![stdio(viewer.dir(), "docs", "docs_tool")])
        .await
        .expect("the resume of a remote-hosted session succeeds");

    assert_eq!(
        skipped(&response),
        vec![("docs".to_string(), "unsupported_remote".to_string())]
    );
    let error = skipped_error(&response);
    assert!(error.contains("another node"), "{error}");
    assert!(
        pids(viewer.dir(), "docs").is_empty(),
        "docs was not started"
    );
    assert!(
        viewer
            .config
            .provider
            .history_store()
            .get_session(&session)
            .await
            .unwrap()
            .is_none(),
        "the session was not started locally"
    );
    let owned = querymt_agent_kernel::agent::session_registry::live_session(
        &owner.handle.registry,
        &session,
    )
    .await
    .expect("the session runs on its node");
    let runtime = owned
        .local()
        .expect("a local session")
        .runtime()
        .await
        .expect("owner runtime");
    assert!(runtime.mcp_servers.client().is_empty());
    assert!(runtime.mcp_tool_state.load().servers.is_empty());
}

/// Remote-hosted session without servers: nothing is reported.
#[cfg(unix)]
#[tokio::test]
async fn remote_hosted_session_without_servers() {
    let (viewer, _owner, session) = attached_remote_session().await;

    let response = viewer
        .resume(&session, vec![])
        .await
        .expect("the resume of a remote-hosted session succeeds");

    assert!(skipped(&response).is_empty());
}

/// Session hosted on another node: `-32002`, and the viewer starts nothing.
#[cfg(unix)]
#[tokio::test]
async fn session_hosted_on_another_node() {
    let (viewer, _owner, session) = attached_remote_session().await;

    let error = tools_request(&viewer.handle, &session)
        .await
        .expect_err("the tools of a remote session cannot be read");

    assert_eq!(i32::from(error.code), -32002);
    assert!(
        format!("{error:?}").contains("another node"),
        "the error says why: {error:?}"
    );
    assert!(
        viewer
            .config
            .provider
            .history_store()
            .get_session(&session)
            .await
            .unwrap()
            .is_none(),
        "the session was not started locally"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn remote_and_restored_sessions_have_no_route() {
    use querymt_agent_core::protocol::{
        ForkSessionRequest, LoadSessionRequest, NewSessionRequest, ResumeSessionRequest,
    };
    use querymt_agent_kernel::test_utils::mcp_resume_rig::NativeFixture;

    let (viewer, owner, remote) = attached_remote_session().await;
    let peer = Arc::new(NativeFixture::default());
    let scope = peer.scope();
    let response = viewer
        .handle
        .resume_session_scoped(
            ResumeSessionRequest::new(remote.clone(), viewer.dir())
                .mcp_servers(NativeFixture::servers()),
            Some(&scope),
        )
        .await
        .unwrap();
    assert_eq!(
        skipped(&response),
        [("project".into(), "unsupported_remote".into())]
    );
    let error = viewer
        .handle
        .load_session_scoped(
            LoadSessionRequest::new(remote.clone(), viewer.dir())
                .mcp_servers(NativeFixture::servers()),
            Some(&scope),
        )
        .await
        .expect_err("remote load must reject native declarations");
    assert_eq!(i32::from(error.code), -32602);
    let error = viewer
        .handle
        .fork_session(
            ForkSessionRequest::new(remote.clone(), viewer.dir())
                .mcp_servers(NativeFixture::servers()),
        )
        .await
        .expect_err("remote fork must reject native declarations");
    assert_eq!(i32::from(error.code), -32602);
    assert!(
        tools_request(&owner.handle, &remote)
            .await
            .unwrap()
            .servers
            .is_empty()
    );
    assert!(peer.operations.lock().is_empty());

    let local = viewer
        .handle
        .new_session_scoped(
            NewSessionRequest::new(viewer.dir()).mcp_servers(NativeFixture::servers()),
            Some(&scope),
        )
        .await
        .unwrap()
        .session_id;
    assert!(
        tools_request(&viewer.handle, local.0.as_ref())
            .await
            .unwrap()
            .tools
            .iter()
            .any(|tool| tool.name == "inspect_project")
    );
    viewer.handle.stop_session(local.0.as_ref()).await.unwrap();
    viewer
        .handle
        .load_session_scoped(
            LoadSessionRequest::new(local.clone(), viewer.dir()),
            Some(&scope),
        )
        .await
        .unwrap();
    assert!(
        tools_request(&viewer.handle, local.0.as_ref())
            .await
            .unwrap()
            .servers
            .is_empty()
    );
    assert_eq!(*peer.operations.lock(), ["discover", "list"]);
}

#[tokio::test]
async fn reject_unavailable_targets_at_loaded_mesh_endpoint() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use querymt_agent_kernel::test_utils::mcp_resume_rig::NativeFixture;
    use querymt_remote::mesh_ingress::InboundAccess;

    let (viewer, owner, session) = attached_remote_session().await;
    let remote = viewer
        .handle
        .registry
        .lock()
        .await
        .get(&session)
        .unwrap()
        .clone();
    let local = owner
        .handle
        .registry
        .lock()
        .await
        .get(&session)
        .unwrap()
        .clone();
    assert!(remote.is_remote());
    assert!(local.local().unwrap().is_alive());
    let key = remote.remote_actor().expect("loaded mesh gateway");
    let gateway =
        kameo::actor::ActorId::new_with_peer_id(key.actor, key.peer.unwrap().parse().unwrap());
    let mesh = crate::test_helpers::fixtures::get_test_mesh().await;
    let forwarded = Arc::new(AtomicUsize::new(0));
    mesh.inbound_router().register::<crate::session_gateway::SessionGateway, crate::wire::GetRuntimeStatus, _, _, _, _>(
        gateway,
        InboundAccess::Sessions,
        {
            let forwarded = forwarded.clone();
            move |_, request| {
                let local = local.clone();
                forwarded.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert_eq!(request.session_id, local.session_id());
                    local.get_runtime_status().await
                }
            }
        },
    );
    // Prove the spy is on the loaded endpoint's forwarding path, not a bookmark.
    remote.get_runtime_status().await.unwrap();
    assert_eq!(forwarded.load(Ordering::SeqCst), 1);

    let peer = Arc::new(NativeFixture::default());
    let scope = peer.scope();
    let attach = viewer
        .handle
        .attach_native_mcp_provider(&session, &scope, NativeFixture::servers().pop().unwrap())
        .await;
    let detach = viewer
        .handle
        .detach_native_mcp_provider(&session, &scope, "00000000-0000-0000-0000-000000000001")
        .await;
    for result in [attach.map(|_| ()), detach] {
        let error = result.expect_err("independent providers cannot target another node");
        assert_eq!(i32::from(error.code), -32002);
        assert!(!format!("{error:?}").contains(&session));
    }
    assert_eq!(forwarded.load(Ordering::SeqCst), 1);
    assert!(peer.operations.lock().is_empty());
    assert!(
        tools_request(&owner.handle, &session)
            .await
            .unwrap()
            .servers
            .is_empty()
    );
}

/// The error text of the first reported skipped server.
fn skipped_error(response: &ResumeSessionResponse) -> String {
    response.meta.as_ref().unwrap()["querymt"]["skippedMcpServers"][0]["error"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}
