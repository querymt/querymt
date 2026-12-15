//! The `querymt/capabilities` answer of builds with the mesh (task 6.6):
//! build "a" is the mesh's extensions with no mesh running, build "b" a LAN
//! mesh with an access store. The kernel's own golden test compares build
//! "c" (no mesh) against the same files; the cases are
//! `querymt_agent_runtime::control::capabilities_baseline_tests`.
//!
//! One process holds one mesh (kameo has one global swarm), so every case is
//! its own test; run the ignored generators with nextest, which starts a
//! process for each test.

use std::sync::Arc;

use querymt_agent_core::protocol::ExtRequest;
use querymt_agent_runtime::control::capabilities_fixtures::{
    Case, PROFILE_METHODS, State, assert_case_report_is_otherwise_unchanged,
    assert_every_listed_method_is_served, names, write,
};
use querymt_agent_runtime::send_agent::SendAgent as _;

use crate::handle::remote_mesh::RemoteMeshExt as _;

/// A case whose handle is composed with the mesh's extensions.
async fn mesh_case(state: State) -> Case {
    // A mesh-only composition: it has no worktree extension, so it has no use
    // for the workspace service of the state.
    Case::new_with(state, |config, _| {
        crate::extension::handle_with_mesh(config)
    })
    .await
}

/// Joins a LAN mesh with an access store, as the fixture of
/// `crates/agent/tests/it/lan_mesh_capabilities.rs` does.
async fn with_lan_mesh(case: Case) -> (Case, querymt_remote::MeshRuntimeHandle) {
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

const NO_FEATURES: State = State {
    workspace: false,
    profiles: false,
};

/// The profile methods are listed when a mesh runs, without profiles.
#[tokio::test]
async fn profile_methods_with_a_mesh() {
    let case = mesh_case(NO_FEATURES).await;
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

/// Covers agent-extensions / Mesh access methods follow the access store.
#[tokio::test]
async fn mesh_access_methods_follow_the_access_store() {
    const ACCESS: [&str; 6] = [
        "querymt/mesh/providerAccountUsage",
        "querymt/mesh/getPeerAccess",
        "querymt/mesh/setPeerAccess",
        "querymt/mesh/clearPeerAccess",
        "querymt/mesh/setPeerQuota",
        "querymt/mesh/resetPeerQuota",
    ];
    let case = mesh_case(NO_FEATURES).await;
    let report = case.report().await;
    let methods = names(&report, "methods");
    assert!(ACCESS.iter().all(|a| !methods.iter().any(|m| m == a)));
    assert!(
        !names(&report, "notifications")
            .iter()
            .any(|n| n == "querymt/mesh/peerAccessChanged")
    );
    assert!(report.get("mesh_access_version").is_none());

    let (case, mesh) = with_lan_mesh(case).await;
    let report = case.report().await;
    let methods = names(&report, "methods");
    assert!(ACCESS.iter().all(|a| methods.iter().any(|m| m == a)));
    assert!(
        names(&report, "notifications")
            .iter()
            .any(|n| n == "querymt/mesh/peerAccessChanged")
    );
    assert_eq!(report["mesh_access_version"], 1);
    mesh.as_mesh_handle().shutdown().await;
}

/// Covers agent-extensions / Mesh method while no mesh is running: the answer
/// of `querymt/mesh/nodes` is the text the code before task 3.1 gave
/// (recorded on 2026-12-11 from `37cca0586`, the tree before group 3, with the
/// same fixture: no mesh, `RUNTIME_FEATURES`).
#[tokio::test]
async fn mesh_method_while_no_mesh_is_running() {
    let case = mesh_case(NO_FEATURES).await;
    let response = case
        .handle
        .ext_method(ExtRequest::new(
            "querymt/mesh/nodes",
            Arc::from(serde_json::value::RawValue::from_string("{}".into()).unwrap()),
        ))
        .await
        .expect("nodes answers while no mesh is running");
    assert_eq!(response.0.get(), r#"{"nodes":[]}"#);
}

/// Every method of a state with a workspace service, profiles and a LAN mesh
/// is served by its handler.
#[tokio::test]
async fn every_listed_method_is_served_with_a_mesh() {
    let case = mesh_case(State {
        workspace: true,
        profiles: true,
    })
    .await;
    let (case, mesh) = with_lan_mesh(case).await;
    assert_every_listed_method_is_served(&case).await;
    mesh.as_mesh_handle().shutdown().await;
}

async fn built_case(
    build: &str,
    state: State,
) -> (Case, Option<querymt_remote::MeshRuntimeHandle>) {
    let case = mesh_case(state).await;
    if build == "b" {
        let (case, mesh) = with_lan_mesh(case).await;
        (case, Some(mesh))
    } else {
        (case, None)
    }
}

async fn golden(build: &str, state_name: &str) {
    let state = State::ALL
        .iter()
        .find(|(name, _)| *name == state_name)
        .expect("state")
        .1;
    let (case, mesh) = built_case(build, state).await;
    assert_case_report_is_otherwise_unchanged(&case, state, build, state_name).await;
    if let Some(mesh) = mesh {
        mesh.as_mesh_handle().shutdown().await;
    }
}

async fn generate(build: &str, state_name: &str) {
    let state = State::ALL
        .iter()
        .find(|(name, _)| *name == state_name)
        .unwrap()
        .1;
    let (case, mesh) = built_case(build, state).await;
    let report = case.report().await;
    write(build, state_name, &report);
    if let Some(mesh) = mesh {
        mesh.as_mesh_handle().shutdown().await;
    }
}

macro_rules! cases {
    ($build:literal, $( $golden:ident, $generate:ident => $state:literal ),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $golden() {
                golden($build, $state).await;
            }

            #[ignore = "writes the capabilities baseline; see the module doc"]
            #[tokio::test]
            async fn $generate() {
                generate($build, $state).await;
            }
        )+
    };
}

cases!("a",
    report_is_otherwise_unchanged_a_plain, generate_a_plain => "plain",
    report_is_otherwise_unchanged_a_workspace, generate_a_workspace => "workspace",
    report_is_otherwise_unchanged_a_profiles, generate_a_profiles => "profiles",
    report_is_otherwise_unchanged_a_workspace_profiles, generate_a_workspace_profiles => "workspace-profiles",
);
cases!("b",
    report_is_otherwise_unchanged_b_plain, generate_b_plain => "plain",
    report_is_otherwise_unchanged_b_workspace, generate_b_workspace => "workspace",
    report_is_otherwise_unchanged_b_profiles, generate_b_profiles => "profiles",
    report_is_otherwise_unchanged_b_workspace_profiles, generate_b_workspace_profiles => "workspace-profiles",
);
