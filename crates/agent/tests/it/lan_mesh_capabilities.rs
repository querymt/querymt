use querymt::plugin::host::PluginRegistry;
use querymt_agent::acp::protocol::ExtRequest;
use querymt_agent::api::{Agent, AgentInfra, Mesh, MeshRuntime};
use querymt_agent::config::{MeshDiscoveryConfig, MeshTomlConfig};
use querymt_agent::send_agent::SendAgent;
use querymt_agent::session::sqlite_storage::SqliteStorage;
use std::sync::Arc;

// A separate test binary keeps LAN-only bootstrap independent of the unit tests'
// shared LAN+Iroh fixture: Kameo permits only one global swarm per process.
#[tokio::test]
async fn lan_mesh_reports_lan_transport_and_rejects_invites() {
    let dir = tempfile::tempdir().expect("test directory");
    let providers = dir.path().join("providers.toml");
    std::fs::write(&providers, "providers = []\n").expect("empty provider config");
    let registry = Arc::new(PluginRegistry::from_path(&providers).expect("registry"));
    let storage = Arc::new(
        SqliteStorage::connect(":memory:".into())
            .await
            .expect("test storage"),
    );
    let disabled = Mesh::disabled();
    assert!(disabled.is_disabled());
    assert!(
        disabled
            .start()
            .await
            .unwrap_err()
            .to_string()
            .contains("disabled")
    );

    let identity = dir.path().join("identity.key");
    let store_path = dir.path().join("identity.key.mesh_state.json");
    let spec = Mesh::from_toml(MeshTomlConfig {
        enabled: true,
        listen: Some("/ip4/127.0.0.1/tcp/0".into()),
        discovery: MeshDiscoveryConfig::None,
        identity_file: Some(identity.to_str().unwrap().into()),
        node_name: Some("fixture-host".into()),
        ..MeshTomlConfig::default()
    });
    std::fs::write(&store_path, "not JSON").unwrap();
    let error = spec.start().await.unwrap_err();
    assert!(error.to_string().contains("mesh access startup"));
    std::fs::write(&store_path, r#"{"version":1,"meshes":{}}"#).unwrap();

    let agent = Agent::builder()
        .provider("mock", "mock")
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .mesh(spec.clone())
        .build()
        .await
        .expect("public agent API starts and publishes the guarded LAN mesh on retry");
    let handle = agent.handle();
    let published = agent.mesh().expect("agent exposes the mesh it started");
    let runtime = published.runtime();
    let reused = MeshRuntime::shared(spec.spec_for_internal_use().clone())
        .await
        .expect("reuse the same mesh state owner")
        .handle();
    let mesh = runtime.as_mesh_handle().clone();
    assert!(Arc::ptr_eq(
        mesh.quota_store(),
        reused.as_mesh_handle().quota_store(),
    ));
    assert!(Arc::ptr_eq(
        mesh.mesh_state_store().unwrap(),
        reused.mesh_state_store().unwrap()
    ));
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store_path).unwrap()).unwrap();
    assert_eq!(saved["version"], 2);
    // The default hybrid preset cannot silently reuse an already running LAN-only host.
    let mismatch = Mesh::shared().start().await.unwrap_err().to_string();
    assert!(
        mismatch.contains("already started with lan mesh"),
        "{mismatch}"
    );
    assert!(mismatch.contains("requested hybrid mesh"), "{mismatch}");

    // A syntactically valid invite with a tampered payload must fail before admission.
    let key = libp2p::identity::Keypair::generate_ed25519();
    let mut invite =
        querymt_remote::invite::InviteStore::load_or_create(&dir.path().join("invites.json"))
            .unwrap()
            .create_invite(
                &key,
                &key.public().to_peer_id().to_string(),
                None,
                None,
                1,
                Default::default(),
            )
            .unwrap();
    invite.grant.mesh_name = Some("tampered".into());
    let error = published.join(invite.encode()).await.unwrap_err();
    assert!(error.to_string().contains("signature"), "{error}");
    assert!(runtime.joined_iroh_scopes().is_empty());

    let response = handle
        .ext_method(ExtRequest::new(
            "querymt/capabilities",
            serde_json::value::to_raw_value(&serde_json::json!({}))
                .unwrap()
                .into(),
        ))
        .await
        .expect("capabilities response");
    let result: serde_json::Value = serde_json::from_str(response.0.get()).unwrap();
    assert_eq!(result["transport"]["mesh_transport"], "lan");
    assert_eq!(result["features"]["mesh"], true);
    assert_eq!(result["features"]["mesh_invites"], false);
    assert_eq!(result["features"]["mesh_leave_forget"], true);
    // The scheduler package reports its flags in the composed runtime; the
    // kernel's golden test leaves them out since task 3.11.
    assert_eq!(result["features"]["schedules"], true);
    assert_eq!(result["features"]["remote_schedules"], true);
    // Every item of an extracted package equals baseline `b` (task 3.15).
    crate::capabilities_golden::assert_extracted_items_equal_baseline(&result, "b");
    assert_eq!(result["mesh_access_version"], 1);
    let request = |method, params| {
        ExtRequest::new(
            method,
            serde_json::value::to_raw_value(&params).unwrap().into(),
        )
    };
    let peer = libp2p::PeerId::random().to_string();
    let read_params = serde_json::json!({"version": 1, "peer_id": peer});
    let response = handle
        .ext_method(request("querymt/mesh/getPeerAccess", read_params))
        .await
        .unwrap();
    let initial: serde_json::Value = serde_json::from_str(response.0.get()).unwrap();
    assert_eq!(initial["outgoing"]["grant"]["mode"], "none");
    let mut updates = handle.subscribe_ext_notifications();
    let await_quota_hint = |hint: querymt_agent::acp::protocol::ExtNotification| {
        assert_eq!(hint.method.as_ref(), "querymt/mesh/peerAccessChanged");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(hint.params.get()).unwrap(),
            serde_json::json!({"version":1,"peer_id":peer,"direction":"outgoing","reason":"quota"})
        );
    };
    let mut params = serde_json::json!({"version": 2, "peer_id": peer,
        "expected_revision": initial["outgoing"]["revision"], "scope": {"provider_id":"fixture","model_id":"offline"},
        "operation":"reconfigure", "limit": {"kind":"finite", "limit_tokens":"9007199254740993", "window":"weekly"}});
    let invalid = handle
        .ext_method(request("querymt/mesh/setPeerQuota", params.clone()))
        .await
        .unwrap_err();
    assert_eq!(invalid.data.unwrap()["code"], "mesh_access_invalid_params");
    assert!(updates.try_recv().is_err());
    params["version"] = serde_json::json!(1);
    let response = handle
        .ext_method(request("querymt/mesh/setPeerQuota", params.clone()))
        .await
        .unwrap();
    let written: serde_json::Value = serde_json::from_str(response.0.get()).unwrap();
    let quota = &written["outgoing"]["quotas"][0];
    assert_eq!(quota["limit"]["limit_tokens"], "9007199254740993");
    assert_eq!(quota["usage"]["available_tokens"], "9007199254740993");
    assert_eq!(quota["active"], false);
    let notification = updates
        .try_recv()
        .expect("committed quota change notification");
    assert_eq!(
        notification.method.as_ref(),
        "querymt/mesh/peerAccessChanged"
    );
    let stale = handle
        .ext_method(request("querymt/mesh/setPeerQuota", params))
        .await
        .unwrap_err();
    assert_eq!(stale.data.unwrap()["code"], "mesh_access_conflict");
    assert!(updates.try_recv().is_err());

    // Use the same durable store as inference, so the ACP reset is tested against
    // an actual outstanding reservation, not a simulated ACP error response.
    use querymt_remote::peer_access::PeerGrantKey;
    use querymt_remote::peer_access::quota::{AttemptUsage, QuotaAttempt};
    let grant = serde_json::json!({"mode":"custom", "sessions":true, "filesystem":false,
        "providers":[{"provider_id":"fixture", "models":{"mode":"selected", "model_ids":["offline"]}}]});
    let set_grant = |revision, grant| {
        request(
            "querymt/mesh/setPeerAccess",
            serde_json::json!({
                "version":1, "peer_id":peer, "expected_revision":revision, "grant":grant
            }),
        )
    };
    let revision = written["outgoing"]["revision"].clone();
    let mut invalid_grant = grant.clone();
    invalid_grant["shell"] = serde_json::json!(true);
    let error = handle
        .ext_method(set_grant(revision.clone(), invalid_grant))
        .await
        .unwrap_err();
    assert_eq!(error.data.unwrap()["code"], "mesh_access_invalid_params");
    assert!(updates.try_recv().is_err());
    let reply = handle
        .ext_method(set_grant(revision, grant.clone()))
        .await
        .unwrap();
    let enabled: serde_json::Value = serde_json::from_str(reply.0.get()).unwrap();
    assert_eq!(enabled["outgoing"]["quotas"][0]["active"], true);
    assert_eq!(enabled["outgoing"]["grant"]["shell"], false);
    let change = updates.try_recv().unwrap();
    let change: serde_json::Value = serde_json::from_str(change.params.get()).unwrap();
    assert_eq!(
        change,
        serde_json::json!({"version":1,"peer_id":peer,"direction":"outgoing","reason":"policy"})
    );

    let revision = enabled["outgoing"]["revision"].clone();
    let reply = handle
        .ext_method(set_grant(revision.clone(), grant))
        .await
        .unwrap();
    let unchanged: serde_json::Value = serde_json::from_str(reply.0.get()).unwrap();
    assert_eq!(unchanged["outgoing"]["revision"], revision);
    assert!(updates.try_recv().is_err());
    let reply = handle
        .ext_method(request("querymt/mesh/nodes", serde_json::json!({})))
        .await
        .unwrap();
    let nodes: serde_json::Value = serde_json::from_str(reply.0.get()).unwrap();
    assert_eq!(nodes["managed_peer_ids"], serde_json::json!([peer]));

    let store = mesh.quota_store();
    let reserved = store
        .reserve(QuotaAttempt {
            peer: PeerGrantKey {
                host: querymt_remote::NodeId::from_peer_id(*mesh.peer_id()),
                peer: querymt_remote::NodeId::parse(&peer).unwrap(),
            },
            provider_id: "fixture".into(),
            model_id: "offline".into(),
            request_id: uuid::Uuid::now_v7(),
            estimate: querymt_remote::peer_access::quota::QuotaEstimate {
                reserved_tokens: 20,
                prompt_tokens: 5,
            },
            now: time::OffsetDateTime::now_utc().unix_timestamp(),
        })
        .await
        .unwrap();
    await_quota_hint(
        tokio::time::timeout(std::time::Duration::from_secs(2), updates.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    store.mark_dispatched(reserved).await.unwrap();
    let scope = serde_json::json!({"provider_id":"fixture", "model_id":"offline"});
    let reset = |revision, scope| {
        request(
            "querymt/mesh/resetPeerQuota",
            serde_json::json!({
                "version":1, "peer_id":peer, "expected_revision":revision, "scope":scope
            }),
        )
    };
    let in_flight = handle
        .ext_method(reset(revision.clone(), scope.clone()))
        .await
        .unwrap_err();
    assert_eq!(
        in_flight.data.unwrap(),
        serde_json::json!({"code":"mesh_quota_in_flight", "scope":scope})
    );
    assert!(updates.try_recv().is_err());

    store
        .settle(reserved, AttemptUsage::Observed(12))
        .await
        .unwrap();
    await_quota_hint(
        tokio::time::timeout(std::time::Duration::from_secs(2), updates.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    let reply = handle.ext_method(reset(revision, scope)).await.unwrap();
    await_quota_hint(updates.try_recv().unwrap());
    let reset: serde_json::Value = serde_json::from_str(reply.0.get()).unwrap();
    let reset_revision = &reset["outgoing"]["revision"];
    let quota_request = |operation, limit| {
        request(
            "querymt/mesh/setPeerQuota",
            serde_json::json!({
                "version": 1, "peer_id": peer, "expected_revision": reset_revision,
                "scope": {"provider_id":"fixture", "model_id":"offline"},
                "operation": operation, "limit": limit
            }),
        )
    };
    // A rejected amount or window edit must not replace the accounting period.
    for (amount, window, code) in [
        ("+100", "weekly", "mesh_access_invalid_params"),
        (
            "9223372036854775808",
            "weekly",
            "mesh_access_invalid_params",
        ),
        ("0", "weekly", "mesh_access_invalid_params"),
        ("100", "monthly", "mesh_quota_reconfigure_required"),
    ] {
        let error = handle
            .ext_method(quota_request(
                "update",
                serde_json::json!({
                    "kind":"finite", "limit_tokens":amount, "window":window
                }),
            ))
            .await
            .unwrap_err();
        assert_eq!(error.data.unwrap()["code"], code);
    }
    assert!(updates.try_recv().is_err());
    let response = handle
        .ext_method(quota_request(
            "update",
            serde_json::json!({
                "kind":"finite", "limit_tokens":"9007199254740993", "window":"weekly"
            }),
        ))
        .await
        .unwrap();
    let unchanged: serde_json::Value = serde_json::from_str(response.0.get()).unwrap();
    assert_eq!(unchanged["outgoing"], reset["outgoing"]);
    assert!(updates.try_recv().is_err());
    let quota = reset["outgoing"]["quotas"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["scope"]["model_id"] == "offline")
        .unwrap();
    assert_eq!(quota["usage"]["known_tokens"], "0");
    assert_eq!(quota["usage"]["reserved_tokens"], "0");
    assert_eq!(quota["usage"]["available_tokens"], "9007199254740993");
    let reply = handle
        .ext_method(set_grant(
            reset["outgoing"]["revision"].clone(),
            serde_json::json!({"mode":"none"}),
        ))
        .await
        .unwrap();
    let revoked: serde_json::Value = serde_json::from_str(reply.0.get()).unwrap();
    assert_eq!(revoked["outgoing"]["grant"]["mode"], "none");
    assert!(
        revoked["outgoing"]["quotas"]
            .as_array()
            .unwrap()
            .iter()
            .all(|q| q["active"] == false)
    );

    let response = handle
        .ext_method(ExtRequest::new(
            "querymt/mesh/status",
            serde_json::value::to_raw_value(&serde_json::json!({}))
                .unwrap()
                .into(),
        ))
        .await
        .expect("mesh status");
    let status: serde_json::Value = serde_json::from_str(response.0.get()).unwrap();
    assert_eq!(status["enabled"], true);
    assert_eq!(status["peer_id"], mesh.peer_id().to_string());
    assert_eq!(status["has_invite_store"], false);
    assert_eq!(status["has_mesh_state_store"], true);
    assert!(
        status["iroh"].is_null(),
        "LAN-only runtime has no iroh endpoint"
    );

    let err = handle
        .ext_method(ExtRequest::new(
            "querymt/mesh/createInvite",
            serde_json::value::to_raw_value(&serde_json::json!({
                "mesh_name": "test-mesh", "max_uses": 2, "ttl": "1h"
            }))
            .unwrap()
            .into(),
        ))
        .await
        .expect_err("LAN-only mesh must reject invite creation");
    assert_eq!(err.code, agent_client_protocol::ErrorCode::INVALID_REQUEST);
    assert!(
        err.data.expect("structured error data")["error"]
            .as_str()
            .expect("error string")
            .contains("iroh transport")
    );
    mesh.shutdown().await;
}

/// Joins a LAN mesh with an access store to `case`'s handle (the fixture the
/// mesh's `capabilities_mesh_tests.rs` has).
async fn with_lan_mesh(
    case: querymt_agent_runtime::control::capabilities_fixtures::Case,
) -> (
    querymt_agent_runtime::control::capabilities_fixtures::Case,
    querymt_remote::MeshRuntimeHandle,
) {
    use querymt_agent::agent::remote::handle::remote_mesh::RemoteMeshExt as _;
    use querymt_remote::{LanDiscovery, LanMeshConfig, MeshRuntimeConfig};
    let deadline = std::time::Duration::from_secs(5);
    let runtime = querymt_remote::bootstrap_mesh_runtime_with_policy(
        &MeshRuntimeConfig {
            enabled: true,
            lan: Some(LanMeshConfig {
                listen: Some("/ip4/127.0.0.1/tcp/0".into()),
                discovery: LanDiscovery::None,
                directory: querymt_remote::DirectoryMode::Cached,
            }),
            iroh_enabled: false,
            iroh_gso: false,
            iroh_dns: None,
            iroh_scopes: vec![],
            identity_file: Some(case.dir().join("identity.key")),
            request_timeout: deadline,
            stream_reconnect_grace: deadline,
            node_name: Some("fixture-host".into()),
            peers: vec![],
            auto_fallback: false,
            access: Default::default(),
        },
        Arc::new(querymt_remote::MeshAccessStore::new(
            querymt_remote::MeshStateStore::in_memory(),
        )),
    )
    .await
    .expect("LAN mesh");
    case.handle.set_mesh(runtime.as_mesh_handle().clone());
    (case, runtime)
}

/// The owned slice of the profiles row, with a LAN mesh running (the fixture is
/// `with_lan_mesh` above, a copy of the one in `capabilities_mesh_tests.rs` of
/// `querymt-agent-mesh`), equals the baseline of build "b" in the plain state.
/// Runs under `remote` only: build "b" is the build with a running mesh.
#[tokio::test]
async fn profiles_row_of_a_running_mesh_equals_the_baseline_of_build_b() {
    use querymt_agent_runtime::control::capabilities_fixtures::{Case, State};
    let case = Case::new_with(
        State {
            workspace: false,
            profiles: false,
        },
        |config, _| querymt_agent::local_handle(config),
    )
    .await;
    let (case, mesh) = with_lan_mesh(case).await;
    let report = case.report().await;
    let row = crate::capabilities_golden::profiles_row();
    assert_eq!(
        row.owned(&report),
        row.owned(&crate::capabilities_golden::baseline("b", "plain")),
        "the profiles row differs from baseline b-plain"
    );
    mesh.as_mesh_handle().shutdown().await;
}

/// The profile methods are listed when a mesh runs, without profiles (moved
/// from the mesh's `capabilities_mesh_tests.rs`, task 9.6: the profile
/// methods are the root's).
#[tokio::test]
async fn profile_methods_with_a_mesh() {
    use querymt_agent_runtime::control::capabilities_fixtures::{
        Case, PROFILE_METHODS, State, names,
    };
    let case = Case::new_with(
        State {
            workspace: false,
            profiles: false,
        },
        |config, _| querymt_agent::local_handle(config),
    )
    .await;
    let (case, mesh) = with_lan_mesh(case).await;
    let report = case.report().await;
    let methods = names(&report, "methods");
    for method in PROFILE_METHODS {
        assert!(methods.iter().any(|m| m == method), "{method} with a mesh");
    }
    assert!(
        names(&report, "notifications")
            .iter()
            .any(|n| n == "querymt/session/delegateModelsChanged")
    );
    mesh.as_mesh_handle().shutdown().await;
}
