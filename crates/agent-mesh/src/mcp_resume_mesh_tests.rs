//! `session/resume` of a session another node hosts (task 6.6), over the
//! shared test mesh; the rig is `querymt_agent_runtime::agent::handle::mcp_resume_tests`.

use std::sync::Arc;

use querymt_agent_runtime::send_agent::SendAgent as _;

use querymt_agent_core::protocol::ResumeSessionResponse;
use querymt_agent_runtime::agent::handle::mcp_resume_tests::{skipped, tools_request};
use querymt_agent_runtime::test_utils::mcp_resume_rig::{Rig, pids, stdio};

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
            std::sync::Arc::new(querymt_agent_runtime::agent::SessionMaterializer::new(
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
    let owned = querymt_agent_runtime::agent::session_registry::live_session(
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

/// The error text of the first reported skipped server.
fn skipped_error(response: &ResumeSessionResponse) -> String {
    response.meta.as_ref().unwrap()["querymt"]["skippedMcpServers"][0]["error"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}
