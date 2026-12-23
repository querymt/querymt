#![cfg(feature = "remote")]
//! Shutdown order of a runtime that has schedules, a mesh and delegation
//! (agent-extensions, "Shutdown of a runtime with schedules, a mesh and
//! delegation"; design D2). The extensions stop in the reverse of their
//! start order: the scheduler first, then delegation with its delegates, then
//! the mesh. Kameo permits one swarm per process: run it with nextest.

use crate::api::{Agent, AgentInfra, Mesh};
use crate::config::{MeshDiscoveryConfig, MeshTomlConfig};
use crate::session::sqlite_storage::SqliteStorage;
use querymt::plugin::host::PluginRegistry;
use querymt_agent_delegation::DelegationHandle as _;
use querymt_agent_mesh::RemoteMeshExt as _;
use std::sync::Arc;

#[tokio::test]
async fn shutdown_of_a_runtime_with_schedules_a_mesh_and_delegation() {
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
        node_name: Some("shutdown-order".into()),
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
        .expect("the agent builds with a mesh and a delegate");

    let handle = agent.handle();
    let scheduler = handle
        .ports()
        .schedule_control()
        .cloned()
        .expect("the root has the scheduler extension");
    assert!(scheduler.available().await, "the scheduler runs");
    let delegate = agent.delegate("coder").expect("the configured member");
    let orchestrator = handle
        .delegation_orchestrator()
        .expect("the root has the delegation service");
    assert!(handle.mesh().is_some(), "the root is in its mesh");

    // Each fact below becomes true once and stays true, so a fact read later
    // in this loop than another that follows it in the stop order can only be
    // true if the stop order held. Read the last event first.
    let observer = tokio::spawn({
        let handle = handle.clone();
        async move {
            loop {
                let mesh_left = handle.mesh().is_none();
                let delegate_stopped = delegate.is_shutdown();
                let delegation_stopping = orchestrator.is_shutting_down();
                let scheduler_gone = !scheduler.available().await;
                if delegation_stopping || delegate_stopped {
                    assert!(
                        scheduler_gone,
                        "delegation began to stop while the scheduler still ran"
                    );
                }
                if mesh_left {
                    assert!(
                        delegation_stopping && delegate_stopped,
                        "the mesh was left before delegation and its delegates stopped"
                    );
                    return;
                }
                tokio::task::yield_now().await;
            }
        }
    });

    agent.shutdown().await;
    tokio::time::timeout(std::time::Duration::from_secs(5), observer)
        .await
        .expect("the mesh was left by the end of shutdown")
        .expect("the stop order held at every observation");
}

/// The start order that the `after` declarations and the list order compute
/// for the extensions of a root built with the default composition of this
/// build (design D2): the mesh before delegation and the scheduler, which
/// reach peers through its resolver. The stop order is the reverse.
#[tokio::test]
async fn lifecycle_order_of_the_default_composition() {
    let dir = tempfile::tempdir().expect("test directory");
    let providers = dir.path().join("providers.toml");
    std::fs::write(&providers, "providers = []\n").expect("empty provider config");
    let registry = Arc::new(PluginRegistry::from_path(&providers).expect("registry"));
    let storage = Arc::new(
        SqliteStorage::connect(":memory:".into())
            .await
            .expect("test storage"),
    );
    let agent = Agent::builder()
        .provider("mock", "mock")
        .infra(AgentInfra {
            plugin_registry: registry,
            storage: Some(storage),
            session_mcp_attachment_source: None,
            event_fanout: None,
        })
        .delegate("coder", |delegate| delegate.provider("mock", "mock"))
        .build()
        .await
        .expect("the agent builds");
    let order: Vec<String> = agent
        .handle()
        .extension_start_order()
        .iter()
        .map(ToString::to_string)
        .collect();
    agent.shutdown().await;
    assert_eq!(
        order,
        [
            "core",
            "sessions",
            "member knowledge delivery",
            "knowledge delivery",
            "profiles",
            "tool images",
            "plugins",
            "acp",
            "worktree",
            "auth",
            "models",
            "recipes",
            "mesh",
            "delegation",
            "remote_sessions",
            "member skills",
            "schedules",
            "member middleware",
            "member hooks",
            "members",
        ],
        "recorded start order; the stop order is the reverse"
    );
    // What the order must keep: the mesh before delegation and the scheduler.
    let position = |id: &str| order.iter().position(|name| name == id).unwrap();
    assert!(position("mesh") < position("delegation"));
    assert!(position("delegation") < position("schedules"));
}
