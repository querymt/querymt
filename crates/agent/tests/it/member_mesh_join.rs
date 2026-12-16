//! Which members are in the mesh of their root (deviations.md DEV-102): the
//! mesh's own `MemberInstaller` composes every member the root derives with
//! the mesh's extensions and joins it to the mesh the root holds once the
//! member is built; `set_mesh` joins the members built already and
//! `clear_mesh` takes them out. They are here, not in the mesh package,
//! because they build members, which is delegation's.
//!
//! Kameo permits one swarm per process: run them with nextest.

use querymt::plugin::host::PluginRegistry;
use querymt_agent::agent::remote::RemoteMeshExt as _;
use querymt_agent::api::{Agent, AgentInfra, Mesh};
use querymt_agent::config::{MeshDiscoveryConfig, MeshTomlConfig};
use querymt_agent::session::sqlite_storage::SqliteStorage;
use querymt_agent_delegation::members::roster_of;
use querymt_agent_delegation::root_fixtures::{protocol_plans, root_over_with_extensions};
use querymt_agent_mesh::test_helpers::fixtures::get_test_mesh;
use querymt_agent_runtime::agent::AgentRuntime;
use querymt_agent_runtime::test_utils::MockLlmProvider;
use std::sync::Arc;

/// A root composed with the mesh's extensions, as the composition root
/// composes it: the configured member `helper` is built, the protocol member
/// `writer` is built on first use.
async fn root() -> (Arc<AgentRuntime>, tempfile::TempDir) {
    let (root, dir, _storage) = root_over_with_extensions(
        querymt_agent_mesh::extension::factories(),
        MockLlmProvider::new(),
        &[],
        Some(protocol_plans("writer")),
        vec![],
        true,
        crate::delegation_fixtures::middleware_parts(),
    )
    .await;
    (root, dir)
}

fn member(root: &AgentRuntime, id: &str) -> Arc<AgentRuntime> {
    roster_of(root)
        .expect("a root with delegation has a roster")
        .local_member(id)
        .unwrap_or_else(|| panic!("the member `{id}` is built"))
}

#[tokio::test]
async fn a_member_built_before_the_join_is_in_the_mesh_after_it() {
    let (root, _dir) = root().await;
    let helper = member(&root, "helper");
    assert!(helper.mesh().is_none(), "the root has no mesh yet");

    root.set_mesh(get_test_mesh().await.clone());

    assert!(helper.mesh().is_some(), "the built member joined the mesh");
    root.shutdown().await;
}

#[tokio::test]
async fn a_member_built_on_first_use_after_the_join_is_in_the_mesh() {
    let (root, _dir) = root().await;
    let roster = roster_of(&root).expect("roster");
    assert!(
        !roster.snapshot().get("writer").expect("listed").is_built(),
        "the protocol member is built on first use"
    );

    root.set_mesh(get_test_mesh().await.clone());
    let writer = member(&root, "writer");

    assert!(
        writer.mesh().is_some(),
        "the member built after the join joined the mesh as it was built"
    );
    root.shutdown().await;
}

#[tokio::test]
async fn a_member_built_after_the_mesh_was_left_has_none() {
    let (root, _dir) = root().await;
    root.set_mesh(get_test_mesh().await.clone());
    let helper = member(&root, "helper");
    assert!(helper.mesh().is_some());

    root.clear_mesh();
    assert!(helper.mesh().is_none(), "the built member left the mesh");
    let writer = member(&root, "writer");

    assert!(
        writer.mesh().is_none(),
        "a member built after the mesh was left has no mesh"
    );
    root.shutdown().await;
}

#[tokio::test]
async fn the_configured_members_of_a_built_root_with_a_mesh_are_in_it() {
    let dir = tempfile::tempdir().expect("test directory");
    let providers = dir.path().join("providers.toml");
    std::fs::write(&providers, "providers = []\n").expect("empty provider config");
    let registry = Arc::new(PluginRegistry::from_path(&providers).expect("registry"));
    let storage = Arc::new(
        SqliteStorage::connect(":memory:".into())
            .await
            .expect("test storage"),
    );
    let spec = Mesh::from_toml(MeshTomlConfig {
        enabled: true,
        listen: Some("/ip4/127.0.0.1/tcp/0".into()),
        discovery: MeshDiscoveryConfig::None,
        identity_file: Some(dir.path().join("identity.key").to_str().unwrap().into()),
        node_name: Some("member-mesh-join".into()),
        ..MeshTomlConfig::default()
    });

    let agent = Agent::builder()
        .provider("mock", "mock")
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .delegate("coder", |delegate| delegate.provider("mock", "mock"))
        .mesh(spec)
        .build()
        .await
        .expect("the agent builds with its mesh");

    let coder = agent.delegate("coder").expect("the configured member");
    assert!(
        coder.mesh().is_some(),
        "the configured member is in the mesh when build() returns"
    );
    agent.shutdown().await;
}
